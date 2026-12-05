//! Dev tool: compare `ry dump-facts` output with an observed runtime profile.
//!
//! ```sh
//! ry-observation-compare --facts facts.json --observed profile.json \
//!     [--root DIR] [--report report.json]
//! ```
//!
//! Prints a text summary. `--report` also writes the JSON report. Exits 1 when
//! any binding is an `unsound` conflict and 2 on invalid input.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ry_testkit::observation::{Facts, Profile, compare};

const USAGE: &str =
    "usage: ry-observation-compare --facts FILE --observed FILE [--root DIR] [--report FILE]";

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::from(1),
        Ok(false) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("ry-observation-compare: {message}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<bool, String> {
    let mut facts = None;
    let mut observed = None;
    let mut root = None;
    let mut report_path = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(flag) = args.next() {
        let slot = match flag.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(false);
            }
            Some("--facts") => &mut facts,
            Some("--observed") => &mut observed,
            Some("--root") => &mut root,
            Some("--report") => &mut report_path,
            _ => return Err(format!("unexpected argument {flag:?}\n{USAGE}")),
        };
        let value = args
            .next()
            .filter(|value| !value.to_string_lossy().starts_with("--"))
            .ok_or_else(|| format!("{flag:?} needs a value\n{USAGE}"))?;
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err(format!("{flag:?} given more than once\n{USAGE}"));
        }
    }
    let (Some(facts), Some(observed)) = (facts, observed) else {
        return Err(USAGE.to_string());
    };
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    // Canonicalize the root exactly as dump-facts canonicalizes file paths
    // (no `\\?\` verbatim prefix on Windows), or nothing would join.
    let root =
        ry_config::canonical_path(&root).map_err(|error| format!("{}: {error}", root.display()))?;

    let facts: Facts = read_json(&facts)?;
    let profile: Profile = read_json(&observed)?;
    let report = compare(&facts, profile, &root)?;
    print!("{}", report.text_summary());
    if let Some(path) = report_path {
        let json = serde_json::to_string_pretty(&report).map_err(|error| error.to_string())?;
        std::fs::write(&path, json + "\n")
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(report.has_unsound())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}
