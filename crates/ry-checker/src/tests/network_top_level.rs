use super::*;

fn network_warnings(source: &str) -> usize {
    check(source).iter().filter(|d| d.code == "RY124").count()
}

fn network_warnings_with(source: &str, setup: impl FnOnce(&mut Checker)) -> usize {
    check_with(source, setup)
        .iter()
        .filter(|d| d.code == "RY124")
        .count()
}

#[test]
fn top_level_and_load_hooks_warn() {
    for source in [
        // The fitzRoy shape: a package data object computed by a
        // download while the namespace is built.
        "season <- utils::download.file('https://example.invalid/x.csv', tempfile())",
        "utils::download.file('https://example.invalid/x.csv', tempfile())",
        "local(utils::download.file('https://example.invalid/x.csv', tempfile()))",
        ".onLoad <- function(libname, pkgname) utils::download.file('https://example.invalid/x', tempfile())",
        ".onAttach <- function(libname, pkgname) { curl::curl_download('https://example.invalid/x', tempfile()) }",
        "httr::GET('https://example.invalid/x')",
        "httr::POST('https://example.invalid/x')",
        "curl::curl_fetch_memory('https://example.invalid/x')",
        "httr2::req_perform(httr2::request('https://example.invalid/x'))",
        "base::socketConnection('example.invalid', port = 80L)",
        "base::url('https://example.invalid/x', open = 'r')",
        "curl::curl('https://example.invalid/x', open = 'r')",
    ] {
        assert_eq!(network_warnings(source), 1, "{source}");
    }
}

#[test]
fn bare_imported_heads_warn_but_bare_unknown_packages_do_not() {
    assert_eq!(
        network_warnings_with(
            "download.file('https://example.invalid/x', tempfile())",
            |c| c.set_imported_from(HashMap::from([(
                "download.file".to_string(),
                "utils".to_string()
            )])),
        ),
        1
    );
    assert_eq!(
        network_warnings_with(
            "curl_download('https://example.invalid/x', tempfile())",
            |c| c.set_imported_from(HashMap::from([(
                "curl_download".to_string(),
                "curl".to_string()
            )])),
        ),
        1
    );
    assert_eq!(
        network_warnings_with(
            "curl_download('https://example.invalid/x', tempfile())",
            |c| c.set_loaded(HashSet::from(["curl".to_string()])),
        ),
        1
    );
    // No import or attachment proves this spelling is curl's function.
    assert_eq!(
        network_warnings("curl_download('https://example.invalid/x', tempfile())"),
        0
    );
}

#[test]
fn ordinary_functions_defaults_and_deferred_connections_stay_quiet() {
    for source in [
        "fetch <- function(u) utils::download.file(u, tempfile())",
        "fetch <- function(u = utils::download.file('https://example.invalid/x', tempfile())) u",
        // `url()` and `curl()` do not connect until opened.
        "con <- base::url('https://example.invalid/x')",
        "con <- base::url('https://example.invalid/x', open = '')",
        "con <- curl::curl('https://example.invalid/x')",
        "con <- base::socketConnection('example.invalid', port = 80L, open = '')",
        "con <- base::url('https://example.invalid/x', open = mode)",
        // A nested closure in a load hook runs only when called.
        ".onLoad <- function(libname, pkgname) { later <- function() utils::download.file('https://example.invalid/x', tempfile()) }",
        // An ordinary function defined after the hook is not the hook:
        // the load-hook frame is popped when the hook body exits, so a
        // same-depth later function is not load-time code.
        ".onLoad <- function(libname, pkgname) NULL\nfetch <- function() utils::download.file('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
}

#[test]
fn guarded_calls_stay_quiet() {
    for source in [
        // Dead bodies never run.
        "if (FALSE) utils::download.file('https://example.invalid/x', tempfile())",
        "while (FALSE) utils::download.file('https://example.invalid/x', tempfile())",
        "if (interactive()) utils::download.file('https://example.invalid/x', tempfile())",
        "if (isTRUE(getOption('mypkg.download'))) utils::download.file('https://example.invalid/x', tempfile())",
        "if (nzchar(Sys.getenv('MYPKG_DOWNLOAD'))) utils::download.file('https://example.invalid/x', tempfile())",
        ".onLoad <- function(libname, pkgname) { if (!interactive()) return(invisible()); utils::download.file('https://example.invalid/x', tempfile()) }",
        // Every disjunct is an opt-in probe: whichever one holds, the
        // then-arm is guarded.
        "if (getOption('mypkg.download') || interactive()) utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DL') != '' || interactive()) utils::download.file('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
    // A non-probe disjunct may be the true one: not guarded.
    assert_eq!(
        network_warnings(
            "if (file.exists('x') || interactive()) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        1
    );
    // The arm that runs when the probe failed is the unguarded one.
    assert_eq!(
        network_warnings(
            "if (interactive()) NULL else utils::download.file('https://example.invalid/x', tempfile())"
        ),
        1
    );
}

#[test]
fn masked_and_dynamic_callees_stay_quiet() {
    for source in [
        "download.file <- function(url, dest) dest; download.file('https://example.invalid/x', tempfile())",
        "GET <- function(url) url; GET('https://example.invalid/x')",
        "get('download.file', envir = asNamespace('utils'))('https://example.invalid/x', tempfile())",
        "f <- utils::download.file; f('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
    // A same-named local function inside a wrapper masks the head too.
    assert_eq!(
        network_warnings(
            "download.file <- function(url, dest) dest\nfetch <- function() download.file('https://example.invalid/x', tempfile())\nfetch()"
        ),
        0
    );
}

#[test]
fn connection_open_uses_argument_matching() {
    // Named formals bind first, so the unnamed `'r'` fills `open`.
    assert_eq!(
        network_warnings("base::url(description = 'https://example.invalid/x', 'r')"),
        1
    );
    assert_eq!(
        network_warnings("curl::curl(url = 'https://example.invalid/x', 'r')"),
        1
    );
    // An unambiguous partial name binds `open`.
    assert_eq!(
        network_warnings("base::url('https://example.invalid/x', op = 'r')"),
        1
    );
    assert_eq!(
        network_warnings("base::socketConnection(host = 'localhost', 80L)"),
        1
    );
    for source in [
        // Neither proves an opened connection: `o` is an ambiguous
        // partial name (`open`/`options`) in current R, and `ope = ''`
        // unambiguously binds `open` to "do not open".
        "base::socketConnection('localhost', port = 80L, o = '')",
        "base::socketConnection('localhost', port = 80L, ope = '')",
        // A computed `open` reached by partial matching stays silent.
        "base::url('https://example.invalid/x', op = mode)",
        "base::url(description = 'https://example.invalid/x', '')",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
}

#[test]
fn wrapper_scan_respects_local_bindings_and_deferred_code() {
    for source in [
        // A function defined locally in the wrapper masks the bare head.
        "fetch <- function() { url <- function(...) NULL; url('https://example.invalid/x', open = 'r') }\nfetch()",
        "fetch <- function() { download.file <- function(u, d) d; download.file('https://example.invalid/x', tempfile()) }\nfetch()",
        // Quoted and delayed code is not executed by calling the wrapper.
        "fetch <- function() quote(utils::download.file('https://example.invalid/x', tempfile()))\nfetch()",
        "fetch <- function() { delayedAssign('x', utils::download.file('https://example.invalid/x', tempfile())) }\nfetch()",
        // A literal-FALSE arm never runs; a literal-TRUE else arm neither.
        "fetch <- function() { if (FALSE) utils::download.file('https://example.invalid/x', tempfile()) }\nfetch()",
        "fetch <- function() { if (TRUE) NULL else utils::download.file('https://example.invalid/x', tempfile()) }\nfetch()",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
    // The executed arm of a literal-TRUE `if` still counts.
    assert_eq!(
        network_warnings(
            "fetch <- function() { if (TRUE) utils::download.file('https://example.invalid/x', tempfile()) }\nfetch()"
        ),
        1
    );
    // A local binding cannot mask a qualified head.
    assert_eq!(
        network_warnings(
            "fetch <- function() { download.file <- function(u, d) d; utils::download.file('https://example.invalid/x', tempfile()) }\nfetch()"
        ),
        1
    );
}

#[test]
fn guard_probe_must_be_established_by_the_condition() {
    for source in [
        // This arm runs specifically in noninteractive sessions.
        "if (identical(interactive(), FALSE)) utils::download.file('https://example.invalid/x', tempfile())",
        "if (identical(Sys.getenv('MYPKG_DOWNLOAD'), '')) utils::download.file('https://example.invalid/x', tempfile())",
        // The probe sits in an unevaluated nested function; the
        // condition's truth says nothing about it.
        "if (length(list(function() interactive())) > 0L) utils::download.file('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 1, "{source}");
    }
    for source in [
        "if (identical(interactive(), TRUE)) utils::download.file('https://example.invalid/x', tempfile())",
        "if (!identical(interactive(), FALSE)) utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD') == '1') utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD') != '') utils::download.file('https://example.invalid/x', tempfile())",
        "if (interactive() && isTRUE(getOption('mypkg.download'))) utils::download.file('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
}

#[test]
fn diverging_guard_requires_base_stop() {
    // A locally defined `stop` returns normally, so the download runs.
    assert_eq!(
        network_warnings(
            ".onLoad <- function(libname, pkgname) { stop <- function(...) NULL; if (!interactive()) stop('skip'); utils::download.file('https://example.invalid/x', tempfile()) }"
        ),
        1
    );
    for source in [
        ".onLoad <- function(libname, pkgname) { if (!interactive()) stop('skip'); utils::download.file('https://example.invalid/x', tempfile()) }",
        // A qualified `base::stop` diverges even beside a local `stop`.
        ".onLoad <- function(libname, pkgname) { stop <- function(...) NULL; if (!interactive()) base::stop('skip'); utils::download.file('https://example.invalid/x', tempfile()) }",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
}

#[test]
fn methods_nested_in_top_level_calls_stay_quiet() {
    // The torch shape: an R6 method body is ordinary function code,
    // however deeply the literal is nested in a top-level call.
    assert_eq!(
        network_warnings(
            "r_session <- R6::R6Class('r_session', public = list(setup = function() { con <- socketConnection(port = 1L, server = TRUE, open = 'a+b') }))"
        ),
        0
    );
    assert_eq!(
        network_warnings(
            "handlers <- list(fetch = function() utils::download.file('https://example.invalid/x', tempfile()))"
        ),
        0
    );
}

#[test]
fn project_wrapper_called_at_top_level_warns_at_the_call() {
    assert_eq!(
        network_warnings(
            "fetch <- function() utils::download.file('https://example.invalid/x', tempfile())\nfetch()"
        ),
        1
    );
    // A guarded wrapper body does not transfer the warning.
    assert_eq!(
        network_warnings(
            "fetch <- function() if (interactive()) utils::download.file('https://example.invalid/x', tempfile())\nfetch()"
        ),
        0
    );
}

#[test]
fn vectorized_and_rhs_still_warns() {
    // `&` evaluates both operands: a network call in its rhs is not
    // guarded by the probe on its lhs. Only `&&` guards the rhs.
    assert_eq!(
        network_warnings(
            "if (getOption('x', FALSE) & utils::download.file('https://example.invalid/x', tempfile())) 1L"
        ),
        1
    );
    assert_eq!(
        network_warnings(
            "if (getOption('x', FALSE) && utils::download.file('https://example.invalid/x', tempfile())) 1L"
        ),
        0
    );
}

#[test]
fn negated_true_while_and_masked_probes() {
    // `while (!TRUE)` is as dead as `while (FALSE)`.
    assert_eq!(
        network_warnings(
            "while (!TRUE) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        0
    );
    // A locally defined `interactive` is not base's opt-in probe.
    assert_eq!(
        network_warnings(
            "interactive <- function() TRUE\nif (interactive()) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        1
    );
    // Nor is a same-named formal inside a load hook.
    assert_eq!(
        network_warnings(
            ".onLoad <- function(libname, pkgname, interactive = function() TRUE) { if (interactive()) utils::download.file('https://example.invalid/x', tempfile()) }"
        ),
        1
    );
    // Qualified `base::interactive()` still guards under a local mask.
    assert_eq!(
        network_warnings(
            "interactive <- function() TRUE\nif (base::interactive()) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        0
    );
}

#[test]
fn masked_wrapper_heads_and_double_negation() {
    // A locally defined `isTRUE` makes the guard unconditional.
    assert_eq!(
        network_warnings(
            "isTRUE <- function(x) TRUE\nif (isTRUE(interactive())) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        1
    );
    // Double negation of a literal is still a literal.
    assert_eq!(
        network_warnings(
            "while (!!FALSE) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        0
    );
    assert_eq!(
        network_warnings(
            "if (!TRUE) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        0
    );
}

#[test]
fn value_position_if_dead_arm_stays_quiet() {
    // The value-position `if` walker folds negated literals too.
    assert_eq!(
        network_warnings(
            "x <- if (!FALSE) 1L else utils::download.file('https://example.invalid/x', tempfile())"
        ),
        0
    );
}

#[test]
fn file_shadowing_respects_source_order() {
    // A mask defined AFTER the guard does not un-guard earlier code.
    assert_eq!(
        network_warnings(
            "if (interactive()) utils::download.file('https://example.invalid/x', tempfile())\ninteractive <- function() FALSE"
        ),
        0
    );
    // The same mask defined before the guard does.
    assert_eq!(
        network_warnings(
            "interactive <- function() FALSE\nif (interactive()) utils::download.file('https://example.invalid/x', tempfile())"
        ),
        1
    );
}

#[test]
fn enabling_probe_fallbacks_do_not_guard() {
    // A fallback that already passes the guard's own test runs the
    // arm with the setting absent: not an explicit opt-in.
    for source in [
        "if (isTRUE(getOption('mypkg.download', TRUE))) utils::download.file('https://example.invalid/x', tempfile())",
        "if (getOption('mypkg.download', TRUE)) utils::download.file('https://example.invalid/x', tempfile())",
        "if (nzchar(Sys.getenv('MYPKG_DOWNLOAD', 'yes'))) utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD', 'true') == 'true') utils::download.file('https://example.invalid/x', tempfile())",
        "if (getOption('mypkg.download', default = TRUE)) utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD', unset = 'true') != 'true') 1L else utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD', 'true') != '') utils::download.file('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 1, "{source}");
    }
    // Disabling or non-enabling fallbacks keep the guard meaning:
    // the unset value cannot take the arm.
    for source in [
        "if (isTRUE(getOption('mypkg.download', FALSE))) utils::download.file('https://example.invalid/x', tempfile())",
        "if (nzchar(Sys.getenv('MYPKG_DOWNLOAD', ''))) utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD', 'false') == 'true') utils::download.file('https://example.invalid/x', tempfile())",
        "if (Sys.getenv('MYPKG_DOWNLOAD', '') != '') utils::download.file('https://example.invalid/x', tempfile())",
        // Mirrored polarity: these arms run only when the value
        // differs from the fallback, which proves explicit
        // configuration.
        "if (Sys.getenv('MYPKG_DOWNLOAD', 'offline') != 'offline') utils::download.file('https://example.invalid/x', tempfile())",
        "if (getOption('mypkg.download', 'offline') == 'offline') 1L else utils::download.file('https://example.invalid/x', tempfile())",
        "if (!getOption('mypkg.disabled', TRUE)) utils::download.file('https://example.invalid/x', tempfile())",
        "if (!isTRUE(getOption('mypkg.disabled', TRUE))) utils::download.file('https://example.invalid/x', tempfile())",
        "if (!nzchar(Sys.getenv('MYPKG_DISABLED', 'yes'))) utils::download.file('https://example.invalid/x', tempfile())",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
}

#[test]
fn quoted_wrapper_bodies_do_not_perform_network() {
    for source in [
        "fetch <- function() bquote(utils::download.file('https://example.invalid/x', tempfile()))\nfetch()",
        "fetch <- function() ~utils::download.file('https://example.invalid/x', tempfile())\nfetch()",
        "fetch <- function() { y ~ utils::download.file('https://example.invalid/x', tempfile()) }\nfetch()",
    ] {
        assert_eq!(network_warnings(source), 0, "{source}");
    }
}

#[test]
fn declarative_stub_network_call_tag_drives_ry124() {
    let stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "myhttp",
            "version": "0.1.0",
            "functions": {
                "fetch": {
                    "params": ["url"],
                    "return": {"mode": "character", "length": "1"},
                    "network_call": true
                },
                "GET": {
                    "params": ["url"],
                    "return": {"mode": "list", "length": "unknown"},
                    "network_call": true
                },
                "url": {
                    "params": ["description"],
                    "return": {"mode": "character", "length": "1"},
                    "network_call": true
                },
                "parse_url": {
                    "params": ["url"],
                    "return": {"mode": "list", "length": "unknown"}
                }
            }
        }"#,
    )
    .unwrap();
    let stubs = Arc::new(std::collections::BTreeMap::from([(
        "myhttp".to_string(),
        stub,
    )]));
    // Qualified top-level call fires RY124, including names shared with built-in
    // network heads (`GET`, `url`) in another package.
    for src in [
        "myhttp::fetch('https://example.invalid/x')",
        "myhttp::GET('https://example.invalid/x')",
        "myhttp::url('https://example.invalid/x')",
    ] {
        assert_eq!(
            network_warnings_with(src, |c| {
                c.set_user_stubs(Arc::clone(&stubs));
            }),
            1,
            "{src}"
        );
    }
    // Attached bare calls — including names colliding with built-in heads
    // (`GET`, `url`, where `myhttp::url` is unconditionally tagged without
    // requiring `open = "r"`) — and wrapper calls fire RY124.
    for src in [
        "library(myhttp)\nfetch('https://example.invalid/x')",
        "library(myhttp)\nGET('https://example.invalid/x')",
        "library(myhttp)\nurl('https://example.invalid/x')",
    ] {
        assert_eq!(
            network_warnings_with(src, |c| {
                c.set_user_stubs(Arc::clone(&stubs));
            }),
            1,
            "{src}"
        );
    }
    assert_eq!(
        network_warnings_with(
            "run <- function() myhttp::fetch('https://example.invalid/x')\nrun()",
            |c| c.set_user_stubs(Arc::clone(&stubs)),
        ),
        1
    );
    // An attached package owning an untagged `GET` must mask built-in
    // `httr::GET` instead of falling through to it.
    let untagged_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "myhttp",
            "version": "0.1.0",
            "functions": {
                "GET": {
                    "params": ["key"],
                    "return": {"mode": "character", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    let untagged_stubs = Arc::new(std::collections::BTreeMap::from([(
        "myhttp".to_string(),
        untagged_stub,
    )]));
    assert_eq!(
        network_warnings_with("library(myhttp)\nGET('k')", |c| {
            c.set_user_stubs(Arc::clone(&untagged_stubs));
        }),
        0
    );
    // A base-stub declarative `network_call` tag must respect local function
    // shadowing on bare top-level calls.
    let base_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "base",
            "version": "0.1.0",
            "functions": {
                "base_fetch": {
                    "params": ["url"],
                    "return": {"mode": "character", "length": "1"},
                    "network_call": true
                }
            }
        }"#,
    )
    .unwrap();
    let base_stubs = Arc::new(std::collections::BTreeMap::from([(
        "base".to_string(),
        base_stub,
    )]));
    assert_eq!(
        network_warnings_with("base_fetch('https://example.invalid/x')", |c| {
            c.set_user_stubs(Arc::clone(&base_stubs));
        }),
        1
    );
    assert_eq!(
        network_warnings_with(
            "base_fetch <- function(u) u\nbase_fetch('https://example.invalid/x')",
            |c| c.set_user_stubs(Arc::clone(&base_stubs)),
        ),
        0
    );
    // Untagged sibling, guarded call, and function-body-only call stay quiet.
    for src in [
        "myhttp::parse_url('https://example.invalid/x')",
        "if (interactive()) myhttp::fetch('https://example.invalid/x')",
        "f <- function() myhttp::fetch('https://example.invalid/x')",
    ] {
        assert_eq!(
            network_warnings_with(src, |c| c.set_user_stubs(Arc::clone(&stubs))),
            0,
            "{src}"
        );
    }
}
