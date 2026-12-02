//! Real-process edit replay. The default one-sample run is a correctness gate;
//! the Performance workflow requests enough warm samples for latency metrics.

// This target uses only the CLI/LSP comparison helpers.
#[allow(dead_code)]
#[path = "integration/harness.rs"]
mod harness;

use harness::{Published, published_from_cli_value, published_from_lsp, ry_binary};
use ry_testkit::{CliProcess, DriverError, FixtureProject, LspSession, file_uri};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

type Session = LspSession;
const DRAIN_IDLE: Duration = Duration::from_millis(60);

#[derive(Deserialize)]
struct Workload {
    schema_version: u32,
    files: BTreeMap<String, String>,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    id: String,
    edit: String,
    reset: String,
    #[serde(rename = "final")]
    final_text: String,
    completion: String,
}

struct Replay {
    live: FixtureProject,
    fresh: FixtureProject,
    session: Session,
    child: ServerProcess,
    binary: PathBuf,
    sources: BTreeMap<String, String>,
    versions: BTreeMap<String, i32>,
    uri_to_path: BTreeMap<String, String>,
    published: BTreeMap<String, Vec<Published>>,
    last_generation: u64,
}

impl Replay {
    fn start(binary: &Path, workload: &Workload) -> Result<(Self, u64), DriverError> {
        let live = FixtureProject::empty()?;
        let fresh = FixtureProject::empty()?;
        let mut uri_to_path = BTreeMap::new();
        for (path, source) in &workload.files {
            live.write_file(path, source)?;
            fresh.write_file(path, source)?;
            uri_to_path.insert(file_uri(&live.path(path))?, path.clone());
        }

        let mut command = Command::new(binary);
        let started = Instant::now();
        let mut child = ServerProcess(
            command
                .arg("server")
                .current_dir(live.root())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::inherit())
                .spawn()?,
        );
        let stdout = child.0.stdout.take().ok_or("server stdout is not piped")?;
        let stdin = child.0.stdin.take().ok_or("server stdin is not piped")?;
        let mut session = LspSession::new(stdout, stdin);
        session.initialize_with_capabilities(
            live.root(),
            json!({"textDocument": {"publishDiagnostics": {"dataSupport": true}}}),
        )?;
        let mark = session.publication_mark();
        for (path, source) in &workload.files {
            session.open(&file_uri(&live.path(path))?, 1, source)?;
        }
        let local_uri = file_uri(&live.path("R/local.R"))?;
        let checkpoint = session.quiesce_diagnostics_timed(&local_uri, mark, DRAIN_IDLE)?;
        let startup_ns = nanos(checkpoint.first_received_at.duration_since(started));
        assert_eq!(checkpoint.first.pointer("/params/version"), Some(&json!(1)));
        let last_generation = completion_generation(&checkpoint.first, None)?
            .ok_or("startup target has no origin-bearing diagnostic")?;

        let mut replay = Self {
            live,
            fresh,
            session,
            child,
            binary: binary.to_path_buf(),
            sources: workload.files.clone(),
            versions: workload.files.keys().map(|p| (p.clone(), 1)).collect(),
            uri_to_path,
            published: BTreeMap::new(),
            last_generation,
        };
        replay.apply_publications(checkpoint.publications);
        // Initial readiness is a real publication plus fresh analysis, not a
        // fixed wait after initialize/didOpen.
        replay.assert_fresh()?;
        Ok((replay, startup_ns))
    }

    fn cli_diagnostics(&self) -> Result<Vec<Published>, DriverError> {
        let output = CliProcess::new(&self.binary).check(
            &self.fresh,
            self.fresh.root(),
            ["--output-format", "json"],
        )?;
        assert!(
            matches!(output.status.code(), Some(0 | 1)),
            "fresh CLI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let values: Vec<Value> = serde_json::from_slice(&output.stdout)?;
        let mut findings: Vec<_> = values
            .iter()
            .map(|value| published_from_cli_value(value, self.fresh.root()))
            .collect();
        findings.sort();
        Ok(findings)
    }

    fn apply_publications(&mut self, publications: BTreeMap<String, Vec<Value>>) {
        for (uri, diagnostics) in publications {
            let relative = self
                .uri_to_path
                .get(&uri)
                .unwrap_or_else(|| panic!("publication outside replay scope: {uri}"));
            let message = json!({"params": {"diagnostics": diagnostics}});
            let normalized =
                published_from_lsp(&message, &self.fresh.path(relative), self.fresh.root());
            self.published.insert(relative.clone(), normalized);
        }
    }

    fn assert_fresh(&self) -> Result<(), DriverError> {
        let expected = self.cli_diagnostics()?;
        let mut actual: Vec<_> = self.published.values().flatten().cloned().collect();
        actual.sort();
        assert_eq!(actual, expected, "live publication differs from fresh CLI");
        Ok(())
    }

    fn edit(&mut self, path: &str, text: &str, completion: &str) -> Result<Value, DriverError> {
        self.fresh.write_file(path, text)?;
        self.sources.insert(path.to_string(), text.to_string());
        let expected = self.cli_diagnostics()?;
        let expected_target: Vec<_> = expected
            .iter()
            .filter(|item| item.path == completion)
            .cloned()
            .collect();

        let edited_version = {
            let version = self.versions.get_mut(path).ok_or("edited path is absent")?;
            *version += 1;
            *version
        };
        let edited_uri = file_uri(&self.live.path(path))?;
        let target_uri = file_uri(&self.live.path(completion))?;
        let target_version = *self
            .versions
            .get(completion)
            .ok_or("completion path is absent")?;
        let mark = self.session.publication_mark();
        let started = Instant::now();
        self.session
            .change(&edited_uri, edited_version, json!([{"text": text}]))?;
        let checkpoint = self
            .session
            .quiesce_diagnostics_timed(&target_uri, mark, DRAIN_IDLE)?;
        assert_eq!(
            checkpoint.first.pointer("/params/version"),
            Some(&json!(target_version)),
            "completion lacks the analyzed open-document version"
        );
        let first = published_from_lsp(
            &checkpoint.first,
            &self.fresh.path(completion),
            self.fresh.root(),
        );
        assert_eq!(first, expected_target, "first target publication is stale");
        // An unchanged caller keeps its document version and can have the
        // same findings in every warm repetition. Its diagnostic origin must
        // therefore advance beyond the previous accepted analysis pass.
        let analysis_generation =
            completion_generation(&checkpoint.first, Some(self.last_generation))?;
        if let Some(generation) = analysis_generation {
            self.last_generation = generation;
        }
        self.apply_publications(checkpoint.publications);
        self.assert_fresh()?;
        Ok(json!({
            "duration_ns": nanos(checkpoint.first_received_at.duration_since(started)),
            "snapshot_sha256": hex_hash(&serde_json::to_vec(&self.sources)?),
            "edited_version": edited_version,
            "completion_version": target_version,
            "analysis_generation": analysis_generation,
            "completion": completion,
        }))
    }

    fn reset_all(&mut self, workload: &Workload) -> Result<(), DriverError> {
        for (path, initial) in &workload.files {
            if self.sources.get(path) != Some(initial) {
                self.edit(path, initial, path)?;
            }
        }
        self.assert_fresh()
    }

    fn finish(mut self) -> Result<(), DriverError> {
        self.session.shutdown()?;
        drop(self.session);
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = self.child.0.try_wait()? {
                break status;
            }
            if Instant::now() > deadline {
                return Err("server did not exit within 5s".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "server did not exit cleanly: {status}");
        Ok(())
    }
}

/// The server child, killed if the replay ends without a clean exit.
///
/// Kill-on-drop is right only once every session holding the child's
/// stdio pipes has dropped: `Replay` declares `session` before `child`
/// (fields drop in declaration order), and `start` and `finish` must drop
/// their session before this wrapper.
struct ServerProcess(Child);

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).expect("measurement fits in u64 nanoseconds")
}

fn hex_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn completion_generation(
    publication: &Value,
    floor: Option<u64>,
) -> Result<Option<u64>, DriverError> {
    let diagnostics = publication
        .pointer("/params/diagnostics")
        .and_then(Value::as_array)
        .ok_or("completion lacks a diagnostic array")?;
    let mut generation = None;
    for diagnostic in diagnostics {
        let next = diagnostic
            .pointer("/data/ry/generation")
            .and_then(Value::as_u64)
            .ok_or("nonempty completion lacks an analysis generation")?;
        if generation.is_some_and(|current| current != next) {
            return Err("one publication combines different analysis generations".into());
        }
        generation = Some(next);
    }
    if let (Some(current), Some(previous)) = (generation, floor)
        && current <= previous
    {
        return Err(
            format!("stale completion generation {current} is not newer than {previous}").into(),
        );
    }
    Ok(generation)
}

fn required_count(name: &str, default: usize) -> usize {
    env::var(name).map_or(default, |value| {
        let count = value
            .parse::<usize>()
            .expect("sample count must be an integer");
        assert!((1..=100).contains(&count), "sample count must be 1..=100");
        count
    })
}

#[test]
fn server_edit_replay_matches_fresh_cli() -> Result<(), DriverError> {
    let workload_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/server-replay/v1.json");
    let workload_bytes = fs::read(&workload_path)?;
    let workload: Workload = serde_json::from_slice(&workload_bytes)?;
    assert_eq!(workload.schema_version, 1);

    let binary = env::var_os("RY_REPLAY_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(ry_binary)
        .canonicalize()?;
    let output = env::var_os("RY_REPLAY_OUTPUT").map(PathBuf::from);
    let samples = required_count("RY_REPLAY_SAMPLES", 1);
    let startups = required_count("RY_REPLAY_STARTUPS", 1);
    if output.is_some() {
        assert!(
            samples >= 30,
            "reported tail latency needs at least 30 warm samples"
        );
        assert!(
            startups >= 5,
            "reported startup median needs five fresh processes"
        );
    }

    let mut startup_ns = Vec::new();
    for _ in 0..startups {
        let (replay, duration) = Replay::start(&binary, &workload)?;
        startup_ns.push(duration);
        replay.finish()?;
    }

    let (mut replay, _) = Replay::start(&binary, &workload)?;
    let mut warm = BTreeMap::new();
    for scenario in &workload.scenarios {
        let mut observations = Vec::new();
        for sample in 0..samples {
            replay.reset_all(&workload)?;
            let reset = scenario.reset.replace("{sample}", &sample.to_string());
            if replay.sources.get(&scenario.edit) != Some(&reset) {
                replay.edit(&scenario.edit, &reset, &scenario.completion)?;
            }
            let final_text = scenario.final_text.replace("{sample}", &sample.to_string());
            observations.push(replay.edit(&scenario.edit, &final_text, &scenario.completion)?);
        }
        warm.insert(scenario.id.clone(), observations);
    }
    replay.finish()?;

    if let Some(path) = output {
        let version = Command::new(&binary).arg("--version").output()?;
        assert!(version.status.success());
        let rustc = Command::new("rustc").arg("-vV").output()?;
        assert!(rustc.status.success());
        let report = json!({
            "schema_version": 1,
            "workload_sha256": hex_hash(&workload_bytes),
            "binary_sha256": hex_hash(&fs::read(&binary)?),
            "binary_version": String::from_utf8(version.stdout)?.trim(),
            "rustc": String::from_utf8(rustc.stdout)?.trim(),
            "rayon_threads": env::var("RAYON_NUM_THREADS").unwrap_or_else(|_| "default".into()),
            "sample_counts": {"startup": startups, "warm_per_scenario": samples},
            "startup_ns": startup_ns,
            "warm": warm,
            "correctness": "passed",
        });
        fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    }
    Ok(())
}
