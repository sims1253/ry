//! Opacity statistics (#809) for `ry check --statistics` (text on stderr)
//! and `ry dump-facts --opacity` (a per-file JSON field). Never diagnostics.

use std::fmt::Write as _;

use ry_checker::{FileOpacity, OpacityReason, OpacitySummary};
use serde_json::{Value, json};

/// Rows shown in the file and callee rankings.
const TOP: usize = 10;

fn share(part: usize, whole: usize) -> String {
    if whole == 0 {
        "n/a".to_string()
    } else {
        format!("{:.1}%", part as f64 * 100.0 / whole as f64)
    }
}

/// The `--statistics` opacity section: project totals, the reason
/// histogram, the most opaque files, and the top unstubbed callees.
pub(crate) fn render_text(files: &[(String, OpacitySummary)]) -> String {
    let mut total = OpacitySummary::default();
    for (_, summary) in files {
        total.merge(summary);
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "ry: opacity: {} call result(s), {} known ({}), {} opaque",
        total.calls,
        total.calls - total.opaque,
        share(total.calls - total.opaque, total.calls),
        total.opaque
    );
    for reason in OpacityReason::ALL {
        let count = total.reasons.get(&reason).copied().unwrap_or(0);
        let _ = writeln!(out, "  {:<20} {count:>5}", reason.as_str());
    }
    let _ = writeln!(out, "  {:<20} {:>5}", "unattributed", total.unattributed());

    let mut ranked: Vec<_> = files
        .iter()
        .filter(|(_, summary)| summary.opaque > 0)
        .collect();
    ranked.sort_by(|(a_path, a), (b_path, b)| b.opaque.cmp(&a.opaque).then(a_path.cmp(b_path)));
    if !ranked.is_empty() {
        let _ = writeln!(out, "ry: most opaque files (opaque/calls):");
        for (path, summary) in ranked.into_iter().take(TOP) {
            let _ = writeln!(out, "  {:>5}/{:<5} {path}", summary.opaque, summary.calls);
        }
    }
    let callees = total.top_unstubbed(TOP);
    if !callees.is_empty() {
        let _ = writeln!(out, "ry: top unstubbed callees by reach (call sites):");
        for (callee, count) in callees {
            let _ = writeln!(out, "  {count:>5} {callee}");
        }
    }
    out
}

fn summary_value(summary: &OpacitySummary) -> Value {
    json!({
        "calls": summary.calls,
        "opaque": summary.opaque,
        "reasons": summary
            .reasons
            .iter()
            .map(|(reason, count)| (reason.as_str(), *count))
            .collect::<std::collections::BTreeMap<_, _>>(),
        "unattributed": summary.unattributed(),
    })
}

/// The `opacity` field of one file in `dump-facts`.
pub(crate) fn export_file(source: &str, opacity: &FileOpacity) -> Value {
    let spans = crate::facts::SourceSpans::new(source);
    let summary = opacity.summary();
    let mut value = summary_value(&summary);
    value["unstubbed_callees"] = json!(summary.unstubbed);
    value["functions"] = opacity
        .function_summaries()
        .into_iter()
        .map(|(function, summary)| {
            let mut entry = summary_value(&summary);
            entry["name"] = json!(function.name);
            entry["span"] = spans.span(function.span);
            entry
        })
        .collect();
    // Every observed call in source order, so a reader can find each
    // opaque call and its reason.
    value["call_sites"] = opacity
        .calls
        .iter()
        .map(|call| {
            json!({
                "span": spans.span(call.span),
                "opaque": call.opaque,
                "reason": call.reason.map(OpacityReason::as_str),
                "callee": call.callee,
                "function": call.function,
            })
        })
        .collect();
    value
}
