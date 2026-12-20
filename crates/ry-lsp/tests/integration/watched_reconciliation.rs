//! Watched-file work converges without a rescue event.
//!
//! The index writer applies events one at a time in arrival order, so an
//! event that arrives while earlier work is in flight is applied after it,
//! and the closed files it touches converge to their current bytes with
//! no later event. Shutdown ends that work: nothing is published after
//! the shutdown response.
//!
//! `a.R`/`b.R`/`c.R` carry directly checkable errors (`never_bound_*`,
//! RY010) and every final state is checked against `ry check`.

use crate::harness;

use harness::{
    ClientSession, Server, cli_diagnostics, file_uri, join_session, normalize_diagnostics,
    spawn_watching_session, sync_barrier,
};
use ry_lsp::test_seam::Seam;
use ry_testkit::FixtureProject;
use serde_json::{Value, json};

/// Await the next publication for `uri` whose diagnostics satisfy
/// `matches`, skipping intermediate publications from earlier passes.
/// Bounded by `tries` awaited publications.
fn await_diagnostics_where(
    session: &mut ClientSession,
    uri: &str,
    matches: impl Fn(&[Value]) -> bool,
    tries: usize,
) -> Vec<Value> {
    let mut mark = session.publication_mark();
    for attempt in 0..tries {
        let publish = session
            .published_diagnostics_after(uri, mark)
            .unwrap_or_else(|error| {
                panic!("publication await failed on attempt {attempt}: {error}")
            });
        let diagnostics = normalize_diagnostics(&publish);
        if matches(&diagnostics) {
            return diagnostics;
        }
        mark = session.publication_mark();
    }
    panic!("no publication for {uri} matched within {tries} attempts");
}

fn has_ry010(diagnostics: &[Value]) -> bool {
    diagnostics.iter().any(|d| d["code"] == json!("RY010"))
}

/// Whether the diagnostics report the binding `` `a` `` at `line`. A use
/// after a `load()` call resolves only through the installed package
/// context's load inventory, which is keyed by the call's byte offset, so
/// this observes the context refresh, not just the re-parse.
fn has_ry010_for_a_at_line(diagnostics: &[Value], line: u64) -> bool {
    diagnostics.iter().any(|d| {
        d["code"] == json!("RY010")
            && d["message"]
                .as_str()
                .is_some_and(|message| message.contains("`a`"))
            && d["range"]["start"]["line"].as_u64() == Some(line)
    })
}

fn cli_flags(fixture: &FixtureProject, name: &str) -> bool {
    cli_diagnostics(fixture.root(), fixture.root(), &[])
        .iter()
        .any(|p| p.path.ends_with(name) && p.code == "RY010")
}

struct Settled {
    fixture: FixtureProject,
    session: ClientSession,
    server: Server,
    a_uri: String,
    b_uri: String,
    c_uri: String,
}

impl Settled {
    fn watched(&mut self, uri: &str) {
        self.session
            .notify(
                "workspace/didChangeWatchedFiles",
                json!({"changes": [{"uri": uri, "type": 2}]}),
            )
            .unwrap();
    }
}

/// [`settled_in`] with `a.R` at the root and no extra files.
fn settled(a_initial: &str) -> Settled {
    settled_in("a.R", a_initial, &[])
}

/// A watching session over `main.R` (clean), `a_relative` (`a_initial`),
/// clean `b.R`/`c.R`, and the `extra` files. Opening `main.R` proves the initial index installed
/// (its pass also publishes `a.R`), and closing it again leaves no
/// document open; the close's clear is the last thing the writer does
/// for it, so the writer is idle on return.
fn settled_in(a_relative: &str, a_initial: &str, extra: &[(&str, &[u8])]) -> Settled {
    let fixture = FixtureProject::empty().unwrap();
    for (relative, bytes) in extra {
        fixture.write_file(relative, *bytes).unwrap();
    }
    fixture.write_file("main.R", "w <- 1L\n").unwrap();
    fixture.write_file(a_relative, a_initial).unwrap();
    fixture.write_file("b.R", "o <- 1L\n").unwrap();
    fixture.write_file("c.R", "p <- 1L\n").unwrap();
    let main_uri = file_uri(&fixture.path("main.R"));
    let a_uri = file_uri(&fixture.path(a_relative));
    let b_uri = file_uri(&fixture.path("b.R"));
    let c_uri = file_uri(&fixture.path("c.R"));
    let (mut session, server) = spawn_watching_session(&[fixture.root()]);
    sync_barrier(&mut session, &main_uri);

    let mark = session.publication_mark();
    session.open(&main_uri, 1, "w <- 1L\n").unwrap();
    session
        .published_diagnostics_after(&main_uri, mark)
        .unwrap();
    session.published_diagnostics_after(&a_uri, mark).unwrap();

    let close_mark = session.publication_mark();
    session
        .notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": main_uri}}),
        )
        .unwrap();
    let cleared = session
        .published_diagnostics_after(&main_uri, close_mark)
        .unwrap();
    assert!(normalize_diagnostics(&cleared).is_empty());
    sync_barrier(&mut session, &main_uri);

    Settled {
        fixture,
        session,
        server,
        a_uri,
        b_uri,
        c_uri,
    }
}

/// Send a watched event for a nonexistent `DESCRIPTION`, which the server
/// classifies as a resolution change: a full scan the test can park.
fn trigger_full_scan(settled: &mut Settled) {
    let fake = format!("{}/DESCRIPTION", file_uri(settled.fixture.root()));
    settled.watched(&fake);
}

/// Events that arrive while a full scan is in flight queue behind it and
/// still converge: `a.R` is fixed and `b.R` broken on disk while the scan
/// that read the old bytes waits to install, then silence.
#[test]
fn events_queued_behind_a_scan_converge() {
    let mut settled = settled("x <- never_bound_here\n");
    assert!(cli_flags(&settled.fixture, "a.R"));

    ry_lsp::test_seam::arm(Seam::Scan);
    trigger_full_scan(&mut settled);
    ry_lsp::test_seam::wait_arrived(Seam::Scan);

    settled.fixture.write_file("a.R", "x <- 1L\n").unwrap();
    let a_uri = settled.a_uri.clone();
    settled.watched(&a_uri);
    settled
        .fixture
        .write_file("b.R", "o <- never_bound_midflight\n")
        .unwrap();
    let b_uri = settled.b_uri.clone();
    settled.watched(&b_uri);
    ry_lsp::test_seam::release(Seam::Scan);

    let a = await_diagnostics_where(&mut settled.session, &a_uri, |d| !has_ry010(d), 4);
    assert!(
        !has_ry010(&a),
        "a.R must converge to its fixed bytes: {a:?}"
    );
    let b = await_diagnostics_where(&mut settled.session, &b_uri, has_ry010, 4);
    assert!(has_ry010(&b), "b.R's event must not be lost: {b:?}");
    assert!(!cli_flags(&settled.fixture, "a.R") && cli_flags(&settled.fixture, "b.R"));

    join_session(settled.session, settled.server);
}

/// A burst of events over two paths, delivered back to back, converges
/// to the final bytes of both.
#[test]
fn event_burst_converges() {
    let mut settled = settled("x <- 1L\n");
    let (b_uri, c_uri) = (settled.b_uri.clone(), settled.c_uri.clone());
    // Seed c.R with an error before the burst so the final clean c.R is a
    // real transition and must publish an empty diagnostics notification.
    settled
        .fixture
        .write_file("c.R", "p <- never_bound_initial\n")
        .unwrap();
    settled.watched(&c_uri);
    let initial_c = await_diagnostics_where(&mut settled.session, &c_uri, has_ry010, 6);
    assert!(has_ry010(&initial_c));

    let burst_mark = settled.session.publication_mark();
    for index in 0..6 {
        settled
            .fixture
            .write_file("b.R", format!("o <- {index}L\n"))
            .unwrap();
        settled.watched(&b_uri);
        settled
            .fixture
            .write_file("c.R", format!("p <- never_bound_{index}\n"))
            .unwrap();
        settled.watched(&c_uri);
    }
    settled
        .fixture
        .write_file("b.R", "o <- never_bound_final\n")
        .unwrap();
    settled.watched(&b_uri);
    settled.fixture.write_file("c.R", "p <- 1L\n").unwrap();
    settled.watched(&c_uri);

    let b = await_diagnostics_where(&mut settled.session, &b_uri, has_ry010, 6);
    assert!(
        has_ry010(&b),
        "the burst's final broken b.R must reach the client"
    );
    // c.R may have already been published in the same pass while awaiting b.R;
    // drain any remaining notifications from `burst_mark` and require that a
    // c.R publication was actually observed.
    let c_store = settled
        .session
        .drain_diagnostics_idle(burst_mark, std::time::Duration::from_millis(500))
        .unwrap();
    let c = c_store
        .get(&c_uri)
        .map(|diags| harness::sorted_diagnostics(diags))
        .expect("expected a c.R publication during the burst");
    assert!(
        !has_ry010(&c),
        "the burst's final clean c.R must reach the client"
    );
    assert!(cli_flags(&settled.fixture, "b.R") && !cli_flags(&settled.fixture, "c.R"));

    join_session(settled.session, settled.server);
}

/// Shutdown requested while the writer is busy with a scan and a watched
/// refresh is queued behind it: the response arrives once the writer
/// stopped, no publication follows it, and `exit` still ends the server.
#[test]
fn shutdown_with_queued_work_publishes_nothing_afterwards() {
    let mut settled = settled("x <- never_bound_here\n");

    ry_lsp::test_seam::arm(Seam::Scan);
    trigger_full_scan(&mut settled);
    ry_lsp::test_seam::wait_arrived(Seam::Scan);
    settled.fixture.write_file("a.R", "x <- 1L\n").unwrap();
    let a_uri = settled.a_uri.clone();
    settled.watched(&a_uri);

    // The raw request/response pair, not `LspSession::shutdown`, which
    // also sends `exit` and would end the server regardless.
    let shutdown = settled
        .session
        .start_request_without_params("shutdown")
        .unwrap();
    ry_lsp::test_seam::release(Seam::Scan);
    settled.session.response("shutdown", shutdown).unwrap();
    let mark = settled.session.publication_mark();
    let leaked = settled.session.published_diagnostics_within(
        &a_uri,
        mark,
        std::time::Duration::from_millis(700),
    );
    assert!(
        matches!(&leaked, Err(e) if e.kind() == std::io::ErrorKind::TimedOut),
        "no publication may follow the shutdown response; got {:?}",
        leaked.ok()
    );

    settled.session.notify("exit", Value::Null).unwrap();
    drop(settled.session);
    let code = harness::join_server(settled.server, std::time::Duration::from_secs(3));
    assert_eq!(code, std::process::ExitCode::SUCCESS, "exit after shutdown");
}

/// Two edits to a closed file in its own `DESCRIPTION` package, queued
/// behind an in-flight scan, converge the package's load inventory: the
/// final bytes move the `load()` call below one use of `a`, so only the
/// use above the call reports.
#[test]
fn package_edits_queued_behind_a_scan_converge_its_load_inventory() {
    let mut settled = settled_in(
        "pkgA/a.R",
        "load(\"data.rda\")\na\n",
        &[
            ("pkgA/DESCRIPTION", b"Package: pkgA\nVersion: 0.0.1\n"),
            (
                "pkgA/data.rda",
                include_bytes!("../../../ry-testkit/testdata/complete-package/data/ordinary.rda"),
            ),
        ],
    );
    assert!(!cli_flags(&settled.fixture, "a.R"));

    ry_lsp::test_seam::arm(Seam::Scan);
    trigger_full_scan(&mut settled);
    ry_lsp::test_seam::wait_arrived(Seam::Scan);
    let a_uri = settled.a_uri.clone();
    for bytes in ["load(\"data.rda\")\na\na\n", "a\nload(\"data.rda\")\na\n"] {
        settled.fixture.write_file("pkgA/a.R", bytes).unwrap();
        settled.watched(&a_uri);
    }
    ry_lsp::test_seam::release(Seam::Scan);

    let a = await_diagnostics_where(
        &mut settled.session,
        &a_uri,
        |d| has_ry010_for_a_at_line(d, 0) && !has_ry010_for_a_at_line(d, 2),
        6,
    );
    assert!(
        has_ry010_for_a_at_line(&a, 0) && !has_ry010_for_a_at_line(&a, 2),
        "only the use above the moved load() call may report: {a:?}"
    );
    assert!(
        cli_flags(&settled.fixture, "a.R"),
        "true-positive control: the CLI flags the use above the load() call"
    );

    join_session(settled.session, settled.server);
}
