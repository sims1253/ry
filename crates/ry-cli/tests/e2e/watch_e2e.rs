//! End-to-end tests for `ry check --watch`: the process stays alive and
//! file-system changes take effect without a restart.
//!
//! Each step waits for the previous pass's output before the next write, so
//! successive writes land at least one 500 ms poll apart and their mtimes
//! differ. Positive assertions wait on output with a deadline instead of
//! sleeping. The two negative controls sleep one [`NEGATIVE_WINDOW`] and then
//! run a positive control, so a stalled watcher fails instead of passing.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A spawned `ry check --watch` plus its captured pipes. The `Drop` impl
/// kills the child so a failed assertion cannot leak a polling process
/// into the rest of the test run.
struct WatchSession {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
}

impl WatchSession {
    /// `root` is the positional check input: a directory to watch, or an
    /// explicit `.R` file whose package ancestors must stay tracked.
    fn spawn(root: &std::path::Path) -> Self {
        Self::spawn_at(None, root)
    }

    /// Like [`WatchSession::spawn`], from `cwd` so `input` can be relative.
    fn spawn_at(cwd: Option<&std::path::Path>, input: &std::path::Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ry"));
        command
            .arg("check")
            .arg("--watch")
            .arg("--color")
            .arg("never")
            .arg(input)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }
        let mut child = command.spawn().expect("failed to spawn ry check --watch");
        let stdout = Arc::new(Mutex::new(String::new()));
        let stderr = Arc::new(Mutex::new(String::new()));
        pump(child.stdout.take(), Arc::clone(&stdout));
        pump(child.stderr.take(), Arc::clone(&stderr));
        Self {
            child,
            stdout,
            stderr,
        }
    }

    fn assert_alive(&mut self, context: &str) {
        assert!(
            self.child
                .try_wait()
                .expect("failed to poll watch process")
                .is_none(),
            "watch process exited early ({context}); stderr: {}",
            self.stderr.lock().unwrap()
        );
    }
}

impl Drop for WatchSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Drain `pipe` line by line into `buffer` on a background thread until
/// EOF (the child exiting or being killed).
fn pump(pipe: Option<impl Read + Send + 'static>, buffer: Arc<Mutex<String>>) {
    let mut reader = BufReader::new(pipe.expect("pipe must be piped"));
    std::thread::spawn(move || {
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            buffer.lock().unwrap().push_str(&line);
            line.clear();
        }
    });
}

/// Wait until `buffer` contains `needle`, polling every 100 ms up to a
/// 30 s deadline. Panics with the full captured output on timeout so a
/// slow machine still fails informatively instead of hanging the suite.
fn wait_for(buffer: &Mutex<String>, needle: &str, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if buffer.lock().unwrap().contains(needle) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "timed out waiting for {what} ({needle:?}); captured: {}",
        buffer.lock().unwrap()
    );
}

/// Wait until `buffer` contains more occurrences of `needle` than `before`.
/// For phases whose signal is a repeated line (another summary, another
/// screenful) rather than a first-appearing marker: returns once a new
/// pass lands, or panics with the full capture on timeout.
fn wait_for_more(buffer: &Mutex<String>, needle: &str, before: usize, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if buffer.lock().unwrap().matches(needle).count() > before {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!(
        "timed out waiting for {what} (a new {needle:?} past {before}); captured: {}",
        buffer.lock().unwrap()
    );
}

/// Minimal valid package metadata with one import binding.
fn write_package_with_import(pkg: &std::path::Path, name: &str) {
    std::fs::create_dir_all(pkg.join("R")).unwrap();
    std::fs::write(
        pkg.join("DESCRIPTION"),
        format!("Package: {name}\nVersion: 0.0.0.9000\n"),
    )
    .unwrap();
    std::fs::write(pkg.join("NAMESPACE"), "importFrom(shiny,tags)\n").unwrap();
}

/// Occurrence count of `needle` in a pumped buffer. Used for
/// disappearance pins: stdout accumulates every screenful, so a finding
/// going quiet is "the count stops growing", not "the text is gone".
fn occurrences(buffer: &Mutex<String>, needle: &str) -> usize {
    buffer.lock().unwrap().matches(needle).count()
}

/// An empty directory enters the watch loop with zero files, and the first
/// created `.R` file is checked.
#[test]
fn watch_stays_alive_on_empty_initial_set_and_picks_up_first_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut session = WatchSession::spawn(tmp.path());

    // An early exit takes milliseconds, so a process alive after two
    // seconds has entered the watch loop.
    std::thread::sleep(Duration::from_secs(2));
    session.assert_alive("empty initial set");
    wait_for(&session.stderr, "watching 0 file(s)", "watch loop entry");

    // The first created file must trigger a re-check that reports its
    // diagnostic: a bare unbound name is an RY010 warning.
    std::fs::write(
        tmp.path().join("main.R"),
        "result <- genuinely_missing_name\n",
    )
    .unwrap();
    wait_for(&session.stdout, "RY010", "first-file diagnostic");
    assert!(
        session
            .stdout
            .lock()
            .unwrap()
            .contains("genuinely_missing_name"),
        "the re-check must name the new finding: {}",
        session.stdout.lock().unwrap()
    );
    session.assert_alive("after first re-check");
}

/// Config inputs reload mid-watch without an R-file edit: baseline
/// deletion, emptying, and restore, `ry.toml` edits, and a broken `ry.toml`
/// or machine `output-format`, which keep the last good config and warn
/// once per episode.
#[test]
fn watch_reloads_config_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let finding = "`genuinely_missing_config_name` is not bound";
    std::fs::write(
        tmp.path().join("watched.R"),
        "result <- genuinely_missing_config_name\n",
    )
    .unwrap();
    // Seed the baseline with the config in place and the same absolute
    // input the session gets, so both key entries by the same paths.
    std::fs::write(tmp.path().join("ry.toml"), "baseline = \"baseline.json\"\n").unwrap();
    let baseline = tmp.path().join("baseline.json");
    let seed = ry_testkit::ry!()
        .arg("check")
        .arg("--write-baseline")
        .arg(&baseline)
        .arg(tmp.path())
        .run();
    assert!(seed.success(), "{seed:?}");
    let seeded = std::fs::read_to_string(&baseline).unwrap();
    assert!(seeded.contains("genuinely_missing_config_name"), "{seeded}");

    let mut session = WatchSession::spawn(tmp.path());
    wait_for(&session.stderr, "watching 1 file(s)", "initial pass");
    wait_for(&session.stderr, "checked 1 file(s)", "initial pass summary");
    assert!(
        !session.stdout.lock().unwrap().contains("RY010"),
        "the seeded baseline must accept the finding: {}",
        session.stdout.lock().unwrap()
    );

    // A deleted config-level baseline settles to none, as a fresh run does.
    std::fs::remove_file(&baseline).unwrap();
    wait_for(
        &session.stderr,
        "could not read baseline",
        "deletion warning",
    );
    wait_for(&session.stdout, finding, "post-deletion diagnostic");

    // An empty baseline accepts nothing.
    let found = occurrences(&session.stdout, finding);
    std::fs::write(&baseline, "{\"version\": 1, \"entries\": []}\n").unwrap();
    wait_for_more(&session.stdout, finding, found, "post-emptying pass");

    // The seeded baseline accepts the finding again.
    let quiet = occurrences(&session.stderr, "0 warning(s)");
    std::fs::write(&baseline, &seeded).unwrap();
    wait_for_more(&session.stderr, "0 warning(s)", quiet, "post-restore pass");

    // Dropping the `baseline` key reports the finding again.
    let found = occurrences(&session.stdout, finding);
    std::fs::write(tmp.path().join("ry.toml"), "").unwrap();
    wait_for_more(&session.stdout, finding, found, "post-config-edit pass");

    // A path-scoped ignore quiets it.
    let quiet = occurrences(&session.stderr, "0 warning(s)");
    std::fs::write(
        tmp.path().join("ry.toml"),
        "[[rule-overrides]]\npaths = [\"*.R\"]\nignore = [\"RY010\"]\n",
    )
    .unwrap();
    wait_for_more(&session.stderr, "0 warning(s)", quiet, "post-ignore pass");

    // A broken ry.toml keeps the ignore and warns once, not once per poll.
    let found = occurrences(&session.stdout, finding);
    std::fs::write(tmp.path().join("ry.toml"), "this is not = = valid toml\n").unwrap();
    let broken = "keeping the last good configuration";
    wait_for(&session.stderr, broken, "broken-config warning");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        occurrences(&session.stderr, broken),
        1,
        "a broken config warns once, not per poll: {}",
        session.stderr.lock().unwrap()
    );
    assert_eq!(
        occurrences(&session.stdout, finding),
        found,
        "the last good config stays in effect: {}",
        session.stdout.lock().unwrap()
    );
    session.assert_alive("while config is broken");

    // Fixing it reloads without the ignore.
    std::fs::write(tmp.path().join("ry.toml"), "").unwrap();
    wait_for(&session.stderr, "parses again", "recovery note");
    wait_for_more(&session.stdout, finding, found, "post-recovery pass");

    // A machine format keeps the human one instead of mixing JSON into the
    // screen clears.
    std::fs::write(tmp.path().join("ry.toml"), "output-format = \"json\"\n").unwrap();
    let machine = "requires the full or concise output format";
    wait_for(&session.stderr, machine, "format-switch warning");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        occurrences(&session.stderr, machine),
        1,
        "a machine format warns once, not per poll: {}",
        session.stderr.lock().unwrap()
    );
    assert!(
        !session
            .stdout
            .lock()
            .unwrap()
            .contains("\"code\": \"RY010\""),
        "the human format must stay in effect: {}",
        session.stdout.lock().unwrap()
    );

    let recovered = occurrences(&session.stderr, "parses again");
    std::fs::remove_file(tmp.path().join("ry.toml")).unwrap();
    wait_for_more(
        &session.stderr,
        "parses again",
        recovered,
        "format recovery note",
    );
    session.assert_alive("after format recovery");
}

/// Dropping a NAMESPACE import re-checks without an R-file edit, whichever
/// form names the input, and restoring it converges back to quiet. The
/// package-root case deletes NAMESPACE, the others empty it. Each form is its
/// own `#[test]` so `cargo test` schedules them in parallel across its thread pool.
fn assert_watch_reacts_to_namespace_edits(
    form: &str,
    package: &str,
    input: &str,
    relative: bool,
    delete: bool,
) {
    let finding = "`tags` is not bound";
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join(package);
    write_package_with_import(&pkg, "namespaceedit");
    std::fs::write(pkg.join("R/use.R"), "page <- tags\n").unwrap();
    let mut session = if relative {
        WatchSession::spawn_at(Some(tmp.path()), std::path::Path::new(input))
    } else {
        WatchSession::spawn(&tmp.path().join(input))
    };
    wait_for(&session.stderr, "watching 1 file(s)", form);
    wait_for(&session.stderr, "checked 1 file(s)", form);
    assert!(
        !session.stdout.lock().unwrap().contains("RY010"),
        "{form}: the initial pass must resolve the import: {}",
        session.stdout.lock().unwrap()
    );

    if delete {
        std::fs::remove_file(pkg.join("NAMESPACE")).unwrap();
    } else {
        std::fs::write(pkg.join("NAMESPACE"), "").unwrap();
    }
    wait_for(&session.stdout, finding, form);

    let found = occurrences(&session.stdout, finding);
    let quiet = occurrences(&session.stderr, "0 warning(s)");
    std::fs::write(pkg.join("NAMESPACE"), "importFrom(shiny,tags)\n").unwrap();
    wait_for_more(&session.stderr, "0 warning(s)", quiet, form);
    assert_eq!(occurrences(&session.stdout, finding), found, "{form}");
    session.assert_alive(form);
}

#[test]
fn watch_reacts_to_namespace_edits_package_root() {
    assert_watch_reacts_to_namespace_edits("package root", "", "", false, true);
}

#[test]
fn watch_reacts_to_namespace_edits_nested_package() {
    assert_watch_reacts_to_namespace_edits("nested package", "pkg", "", false, false);
}

#[test]
fn watch_reacts_to_namespace_edits_package_subdirectory() {
    assert_watch_reacts_to_namespace_edits("package subdirectory", "pkg", "pkg/R", false, false);
}

#[test]
fn watch_reacts_to_namespace_edits_explicit_file() {
    assert_watch_reacts_to_namespace_edits("explicit file", "pkg", "pkg/R/use.R", false, false);
}

#[test]
fn watch_reacts_to_namespace_edits_relative_file() {
    assert_watch_reacts_to_namespace_edits("relative file", "pkg", "pkg/R/use.R", true, false);
}
