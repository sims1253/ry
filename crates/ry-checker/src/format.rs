//! Diagnostic output formatters. Matches ty's `--output-format` choices.
//!
//! - `full`: multi-line with source context and span underlining.
//! - `concise`: `path:line:col: severity: [CODE] message`, one per line.
//! - `json`: a single JSON array of diagnostic objects.
//! - `github`: GitHub Actions workflow-command annotations.
//! - `gitlab`: GitLab Code Quality JSON report.
//! - `junit`: JUnit XML report for CI test aggregation.
//!
//! A diagnostic from a preview rule carries a `[preview]` message prefix in
//! every format except `json`, which instead adds `"preview": true` and
//! keeps the message as is.

use crate::rules::{self, RuleStatus};
use crate::{Diagnostic, Fix, Related, Severity};
use serde::Serialize;
use std::borrow::Cow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Full,
    Concise,
    Json,
    Github,
    Gitlab,
    Junit,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "full" => Some(Self::Full),
            "concise" => Some(Self::Concise),
            "json" => Some(Self::Json),
            "github" => Some(Self::Github),
            "gitlab" => Some(Self::Gitlab),
            "junit" => Some(Self::Junit),
            _ => None,
        }
    }

    /// Whether this format is read by humans (and may carry color), as
    /// opposed to the machine-readable schemas that must stay stable.
    pub fn is_human(self) -> bool {
        matches!(self, Self::Full | Self::Concise)
    }
}

#[derive(Debug, Serialize)]
struct JsonDiagnostic<'a> {
    code: &'a str,
    severity: &'a str,
    message: &'a str,
    path: &'a str,
    line: usize,
    column: usize,
    confidence: &'a str,
    /// Present only for preview rules, so stable output is unchanged.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    preview: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related: Vec<JsonRelated<'a>>,
    /// At most one fix today; omitted when there is none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fixes: Vec<JsonFix<'a>>,
}

#[derive(Debug, Serialize)]
struct JsonFix<'a> {
    message: &'a str,
    applicability: &'a str,
    edits: Vec<JsonEdit<'a>>,
}

#[derive(Debug, Serialize)]
struct JsonEdit<'a> {
    path: &'a str,
    start: JsonPosition,
    end: JsonPosition,
    replacement: &'a str,
}

/// A 1-based line and Unicode-scalar column, as for diagnostics.
#[derive(Debug, Serialize)]
struct JsonPosition {
    line: usize,
    column: usize,
}

/// The fix with every edit located in its file's source, or `None` when
/// an edit does not fit: ry never guesses an edit location.
fn json_fix<'a>(
    fix: &'a Fix,
    srcs: &std::collections::HashMap<String, String>,
) -> Option<JsonFix<'a>> {
    let edits = fix
        .edits
        .iter()
        .map(|edit| {
            let src = srcs.get(&edit.path)?;
            edit.fits(src).then(|| JsonEdit {
                path: &edit.path,
                start: position(src, edit.range.start),
                end: position(src, edit.range.end),
                replacement: &edit.replacement,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(JsonFix {
        message: &fix.message,
        applicability: fix.applicability.as_str(),
        edits,
    })
}

/// The 1-based line and Unicode-scalar column of byte `offset`, which
/// must be a char boundary of `src`.
fn position(src: &str, offset: usize) -> JsonPosition {
    debug_assert!(
        src.is_char_boundary(offset),
        "offset {offset} is not a char boundary"
    );
    let prefix = &src[..offset];
    let line_start = prefix.rfind('\n').map_or(0, |newline| newline + 1);
    JsonPosition {
        line: prefix.matches('\n').count() + 1,
        column: prefix[line_start..].chars().count() + 1,
    }
}

fn is_preview(d: &Diagnostic) -> bool {
    rules::status(d.code) == RuleStatus::Preview
}

/// The message with the `[preview]` label that text formats and LSP show.
pub fn labelled_message(d: &Diagnostic) -> Cow<'_, str> {
    if is_preview(d) {
        Cow::Owned(format!("[preview] {}", d.message))
    } else {
        Cow::Borrowed(&d.message)
    }
}

/// A related item. The location is omitted, never guessed, when its span
/// does not fit the available source.
#[derive(Debug, Serialize)]
struct JsonRelated<'a> {
    message: &'a str,
    #[serde(flatten)]
    location: Option<JsonLocation<'a>>,
}

#[derive(Debug, Serialize)]
struct JsonLocation<'a> {
    path: &'a str,
    line: usize,
    column: usize,
}

/// Render diagnostics with optional ANSI styling for human-readable formats.
/// Machine-readable formats ignore `color` so their schemas remain stable.
pub fn render_with_color(
    diags: &[Diagnostic],
    format: OutputFormat,
    srcs: &std::collections::HashMap<String, String>,
    color: bool,
) -> String {
    match format {
        OutputFormat::Concise => {
            let mut out = String::new();
            for d in diags {
                write_concise_header(&mut out, d, srcs, color);
            }
            out
        }
        OutputFormat::Full => {
            // Like `concise` but adds the source line and a caret under
            // the span. Falls back to the concise form
            // when the source text isn't available.
            use std::fmt::Write as _;
            let mut out = String::new();
            for d in diags {
                let col = write_concise_header(&mut out, d, srcs, color);
                if let Some(src_line) = srcs
                    .get(&d.path)
                    .and_then(|src| line_containing(src, d.span.start))
                {
                    // The source line, then a caret line underlining the
                    // WHOLE span (`^~~~~`), not just a single `^`. Indent
                    // to the (1-based) char column; the underline width is
                    // the span's char width on this line (clamped to at
                    // least 1 and to the remainder of the line; multi-line
                    // spans underline to the line's end).
                    let _ = writeln!(out, "  {}", src_line);
                    let underline_width = span_char_width(d, src_line);
                    let tilde = "~".repeat(underline_width.saturating_sub(1));
                    let underline = format!("^{}", tilde);
                    let _ = writeln!(
                        out,
                        "  {}{}",
                        " ".repeat(col.saturating_sub(1)),
                        styled_underline(&underline, d.severity, color)
                    );
                }
                for related in &d.related {
                    match related_location(related, srcs) {
                        Some((src, range, line, column)) => {
                            let _ = writeln!(
                                out,
                                "  note: {}:{line}:{column}: {}",
                                related.path, related.message
                            );
                            if let Some(src_line) = line_containing(src, range.start) {
                                let _ = writeln!(out, "    {}", src_line);
                                let underline_width =
                                    range_char_width(src, range.start..range.end, src_line);
                                let tilde = "~".repeat(underline_width.saturating_sub(1));
                                let underline = format!("^{}", tilde);
                                let _ = writeln!(
                                    out,
                                    "    {}{}",
                                    " ".repeat(column.saturating_sub(1)),
                                    styled_underline(&underline, Severity::Info, color)
                                );
                            }
                        }
                        None => {
                            let _ = writeln!(out, "  note: {}", related.message);
                        }
                    }
                }
            }
            out
        }
        OutputFormat::Json => {
            let items: Vec<JsonDiagnostic<'_>> = diags
                .iter()
                .map(|d| {
                    let (line, col) = line_col(d, srcs);
                    JsonDiagnostic {
                        code: d.code,
                        severity: d.severity.as_str(),
                        message: &d.message,
                        path: &d.path,
                        line,
                        column: col,
                        confidence: d.confidence.as_str(),
                        preview: is_preview(d),
                        related: d
                            .related
                            .iter()
                            .map(|related| JsonRelated {
                                message: &related.message,
                                location: related_position(related, srcs).map(|(line, column)| {
                                    JsonLocation {
                                        path: &related.path,
                                        line,
                                        column,
                                    }
                                }),
                            })
                            .collect(),
                        fixes: d.fix.iter().filter_map(|fix| json_fix(fix, srcs)).collect(),
                    }
                })
                .collect();
            serde_json::to_string_pretty(&items)
                .unwrap_or_else(|e| format!("{{\"error\": \"{}\"}}", e))
        }
        OutputFormat::Github => {
            let mut out = String::new();
            for d in diags {
                let level = match d.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    Severity::Info => "notice",
                };
                out.push_str(&format!(
                    "::{} file={},line={},col={}::{}: {}\n",
                    level,
                    d.path,
                    d.span.line + 1,
                    char_col_for(d, srcs),
                    d.code,
                    labelled_message(d)
                ));
            }
            out
        }
        OutputFormat::Gitlab => {
            let entries: Vec<serde_json::Value> = diags
                .iter()
                .map(|d| {
                    let severity = match d.severity {
                        Severity::Error => "major",
                        Severity::Warning => "minor",
                        Severity::Info => "info",
                    };
                    serde_json::json!({
                        "description": labelled_message(d),
                        "check_name": d.code,
                        "fingerprint": format!("{}:{}:{}", d.path, d.span.start, d.code),
                        "severity": severity,
                        "location": {
                            "path": d.path,
                            "lines": { "begin": d.span.line + 1 }
                        }
                    })
                })
                .collect();
            serde_json::to_string_pretty(&entries).unwrap_or_default() + "\n"
        }
        OutputFormat::Junit => {
            let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
            let errors = diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .count();
            let warnings = diags
                .iter()
                .filter(|d| d.severity == Severity::Warning)
                .count();
            out.push_str("<testsuites name=\"ry\">\n");
            out.push_str(&format!(
                "  <testsuite name=\"ry-check\" errors=\"{}\" failures=\"{}\" tests=\"{}\">\n",
                errors,
                warnings,
                diags.len()
            ));
            for d in diags {
                let tag = match d.severity {
                    Severity::Error => "error",
                    Severity::Warning => "failure",
                    Severity::Info => "system-out",
                };
                out.push_str(&format!(
                    "    <testcase name=\"{}: {}:{}\" classname=\"{}\">\n",
                    d.code,
                    d.path,
                    d.span.line + 1,
                    d.path
                ));
                // XML-escape the message.
                let escaped = labelled_message(d)
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('"', "&quot;");
                out.push_str(&format!(
                    "      <{} message=\"{}\" type=\"{}\">\n",
                    tag, escaped, d.code
                ));
                out.push_str(&format!(
                    "        {}:{}:{}: {}: {}\n      </{}>\n    </testcase>\n",
                    d.path,
                    d.span.line + 1,
                    char_col_for(d, srcs),
                    d.code,
                    escaped,
                    tag
                ));
            }
            out.push_str("  </testsuite>\n</testsuites>\n");
            out
        }
    }
}

fn styled_severity(severity: Severity, color: bool) -> String {
    let label = severity.as_str();
    if !color {
        return label.to_string();
    }
    let ansi = severity_ansi(severity);
    format!("\x1b[{ansi}m{label}\x1b[0m")
}

/// Write the `path:line:col: severity: [CODE] message` header shared by
/// the concise and full formats, returning the 1-based char column (which
/// the full format reuses to indent its caret line).
fn write_concise_header(
    out: &mut String,
    d: &Diagnostic,
    srcs: &std::collections::HashMap<String, String>,
    color: bool,
) -> usize {
    use std::fmt::Write as _;
    let (line, col) = line_col(d, srcs);
    let _ = writeln!(
        out,
        "{}:{}:{}: {}: {} {}",
        d.path,
        line,
        col,
        styled_severity(d.severity, color),
        styled_code(d.code, color),
        labelled_message(d)
    );
    col
}

fn styled_code(code: &str, color: bool) -> String {
    if color {
        format!("\x1b[36;1m[{code}]\x1b[0m")
    } else {
        format!("[{code}]")
    }
}

fn styled_underline(underline: &str, severity: Severity, color: bool) -> String {
    if !color {
        return underline.to_string();
    }
    let ansi = severity_ansi(severity);
    format!("\x1b[{ansi}m{underline}\x1b[0m")
}

fn severity_ansi(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "31;1",
        Severity::Warning => "33;1",
        Severity::Info => "34;1",
    }
}

fn line_col(d: &Diagnostic, srcs: &std::collections::HashMap<String, String>) -> (usize, usize) {
    let line = srcs
        .get(&d.path)
        .and_then(|src| src.get(..d.span.start.min(src.len())))
        .map(|prefix| prefix.matches('\n').count() + 1)
        .unwrap_or_else(|| d.span.line + 1);
    let col = char_col_for(d, srcs);
    (line, col)
}

/// The source text, validated byte range, and 1-based line / Unicode-scalar
/// column of a related span, when it fits its own file's source text.
fn related_location<'a>(
    related: &Related,
    srcs: &'a std::collections::HashMap<String, String>,
) -> Option<(&'a str, std::ops::Range<usize>, usize, usize)> {
    let src = srcs.get(&related.path)?.as_str();
    let range = related.range_in(src)?;
    let JsonPosition { line, column } = position(src, range.start);
    Some((src, range, line, column))
}

/// The 1-based line and Unicode-scalar column of a related span, when it
/// fits its file's source text.
fn related_position(
    related: &Related,
    srcs: &std::collections::HashMap<String, String>,
) -> Option<(usize, usize)> {
    let (_, _, line, column) = related_location(related, srcs)?;
    Some((line, column))
}

/// The char width of `raw_width` bytes starting at `start_byte` within
/// `src_line` (at least 1). Clamps both endpoints down to UTF-8 char
/// boundaries so synthetic spans (e.g. `Span(0, 1)` on a leading UTF-8 BOM
/// or multi-byte character) never panic.
fn slice_char_width(src_line: &str, start_byte: usize, raw_width: usize) -> usize {
    let start_byte = src_line.floor_char_boundary(start_byte.min(src_line.len()));
    let end_byte =
        src_line.floor_char_boundary(start_byte.saturating_add(raw_width).min(src_line.len()));
    let width = if end_byte > start_byte {
        src_line[start_byte..end_byte].chars().count()
    } else {
        0
    };
    width.max(1)
}

/// The char width of `range` on its starting `src_line` (at least 1). Multi-line
/// spans underline to the end of `src_line`.
fn range_char_width(src: &str, range: std::ops::Range<usize>, src_line: &str) -> usize {
    let bounded = src.floor_char_boundary(range.start.min(src.len()));
    let line_start = src[..bounded].rfind('\n').map_or(0, |i| i + 1);
    let start_byte = bounded.saturating_sub(line_start);
    let raw_width = range.end.saturating_sub(range.start);
    slice_char_width(src_line, start_byte, raw_width)
}

/// The char width of a diagnostic's span on its source line (at least
/// 1). Used to underline the whole span (`^~~~~`) rather than a single
/// caret. `d.span.end - d.span.start` is the byte width; we clamp to the
/// remainder of the line (multi-line spans underline to the line's end)
/// and convert bytes to chars via the line text.
fn span_char_width(d: &Diagnostic, src_line: &str) -> usize {
    // `d.span.col` is the byte column of the span start within the line.
    // The span's byte width is `end - start`; clamp to the line's end
    // (multi-line spans underline to the line's end) and convert to a
    // char count via the line slice. At least 1 so a zero-width span
    // still shows a single `^`.
    let raw_width = d.span.end.saturating_sub(d.span.start);
    slice_char_width(src_line, d.span.col, raw_width)
}

/// Render a human-visible (1-based) character column for a diagnostic.
/// `Span::col` is a BYTE column; non-ASCII lines would otherwise show the
/// wrong column. When the source line is available, convert via
/// `byte_col_to_char_col`; otherwise fall back to the raw byte column
///.
fn char_col_for(d: &Diagnostic, srcs: &std::collections::HashMap<String, String>) -> usize {
    match srcs
        .get(&d.path)
        .and_then(|src| line_containing(src, d.span.start))
    {
        Some(line) => ry_core::parser::byte_col_to_char_col(line, d.span.col) + 1,
        None => d.span.col + 1,
    }
}

/// Borrow the single line of `src` that contains byte offset `pos`, as a
/// `&str` slice of the original source (no allocation).
fn line_containing(src: &str, pos: usize) -> Option<&str> {
    let bounded = src.floor_char_boundary(pos.min(src.len()));
    // Start of the line: byte after the preceding '\n' (or 0).
    let start = src[..bounded].rfind('\n').map(|i| i + 1).unwrap_or(0);
    // End of the line: the next '\n' (or end of source).
    let end = src[bounded..]
        .find('\n')
        .map(|i| bounded + i)
        .unwrap_or(src.len());
    src.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ry_core::Span;

    fn render(
        diags: &[Diagnostic],
        format: OutputFormat,
        srcs: &std::collections::HashMap<String, String>,
    ) -> String {
        render_with_color(diags, format, srcs, false)
    }

    fn diag(code: &'static str, sev: Severity) -> Diagnostic {
        Diagnostic::new(sev, Span::new(0, 1, 0, 0), "x.R", code, "msg")
    }

    #[test]
    fn concise_format() {
        let d = vec![diag("RY040", Severity::Error)];
        let mut srcs = std::collections::HashMap::new();
        srcs.insert("x.R".to_string(), "y\n".to_string());
        let out = render(&d, OutputFormat::Concise, &srcs);
        assert!(out.contains("x.R:1:1: error: [RY040] msg"));
    }

    #[test]
    fn full_format_shows_source_line_and_caret() {
        // `full` = concise line + the source line + a
        // caret under the span's column. Span points at the second char
        // (byte col 1) of `ab`.
        let d = vec![Diagnostic::new(
            Severity::Error,
            Span::new(1, 2, 0, 1),
            "x.R",
            "RY040",
            "msg",
        )];
        let mut srcs = std::collections::HashMap::new();
        srcs.insert("x.R".to_string(), "ab\n".to_string());
        let out = render(&d, OutputFormat::Full, &srcs);
        assert!(
            out.contains("x.R:1:2: error: [RY040] msg"),
            "header line: {out}"
        );
        assert!(out.contains("  ab"), "source line: {out}");
        // Caret indented to column 2 (one space, then ^).
        assert!(out.contains("   ^"), "caret under col 2: {out}");
    }

    #[test]
    fn full_format_falls_back_when_source_absent() {
        // No srcs entry: behave like concise (no source/caret lines).
        let d = vec![diag("RY040", Severity::Error)];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Full, &srcs);
        assert!(out.contains("x.R:1:1: error: [RY040] msg"));
        assert!(!out.contains("  ^"), "no caret without source: {out}");
    }

    /// A finding relating to a span of `f <- function(é, 𝑥) 1`; `𝑥` is
    /// bytes 18..22. The related location is never guessed: past the end,
    /// inside `𝑥`, reversed, or without source, only the message remains.
    #[test]
    fn related_items_render_in_full_and_json_only() {
        let srcs = [("x.R".to_string(), "f <- function(é, 𝑥) 1\n".to_string())];
        let srcs: std::collections::HashMap<_, _> = srcs.into_iter().collect();
        let related = |start, end| {
            vec![diag("RY091", Severity::Warning).with_related(vec![Related {
                path: "x.R".into(),
                span: Span::new(start, end, 0, start),
                message: "declared here".into(),
            }])]
        };
        let json = |d: &[Diagnostic], srcs| {
            let out: serde_json::Value =
                serde_json::from_str(&render(d, OutputFormat::Json, srcs)).unwrap();
            out[0]["related"].clone()
        };
        let d = related(18, 22);
        let located = serde_json::json!([{"message": "declared here", "path": "x.R", "line": 1, "column": 18}]);
        assert_eq!(json(&d, &srcs), located);
        let full = render(&d, OutputFormat::Full, &srcs);
        assert!(
            full.ends_with(
                "\n  note: x.R:1:18: declared here\n    f <- function(é, 𝑥) 1\n                     ^\n"
            ),
            "{full}"
        );
        let mut without = d.clone();
        without[0].related.clear();
        assert!(!render(&without, OutputFormat::Json, &srcs).contains("related"));
        for format in [
            OutputFormat::Concise,
            OutputFormat::Github,
            OutputFormat::Gitlab,
            OutputFormat::Junit,
        ] {
            assert_eq!(render(&d, format, &srcs), render(&without, format, &srcs));
        }
        let none = std::collections::HashMap::new();
        for (d, srcs) in [
            (related(18, 99), &srcs),
            (related(19, 22), &srcs),
            (related(22, 18), &srcs),
            (d, &none),
        ] {
            assert_eq!(
                json(&d, srcs),
                serde_json::json!([{"message": "declared here"}])
            );
            let full = render(&d, OutputFormat::Full, srcs);
            assert!(full.ends_with("\n  note: declared here\n"), "{full}");
        }
    }

    #[test]
    fn json_format_parses() {
        let d = vec![diag("RY001", Severity::Warning)];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Json, &srcs);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed[0]["code"], "RY001");
        assert_eq!(parsed[0]["severity"], "warning");
        assert_eq!(parsed[0]["confidence"], "medium");
        assert!(parsed[0].get("preview").is_none(), "{out}");
    }

    #[test]
    fn preview_rules_are_labelled_in_every_format() {
        let preview = vec![diag(rules::TEST_PREVIEW.code, Severity::Warning)];
        let stable = vec![diag("RY010", Severity::Warning)];
        let srcs = std::collections::HashMap::new();
        for format in [
            OutputFormat::Full,
            OutputFormat::Concise,
            OutputFormat::Github,
            OutputFormat::Gitlab,
            OutputFormat::Junit,
        ] {
            let out = render(&preview, format, &srcs);
            assert!(out.contains("[preview] msg"), "{format:?}: {out}");
            let out = render(&stable, format, &srcs);
            assert!(!out.contains("[preview]"), "{format:?}: {out}");
        }
        let out = render(&preview, OutputFormat::Json, &srcs);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed[0]["preview"], true, "{out}");
        assert_eq!(parsed[0]["message"], "msg", "{out}");
    }

    #[test]
    fn github_format_emits_workflow_command() {
        let d = vec![diag("RY040", Severity::Error)];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Github, &srcs);
        // Spans are 0-indexed; GitHub expects 1-indexed, so line/col are +1.
        assert!(out.contains("::error file=x.R,line=1,col=1::RY040: msg"));
    }

    #[test]
    fn github_format_severity_levels() {
        let d = vec![
            diag("RY040", Severity::Error),
            diag("RY010", Severity::Warning),
            diag("RY001", Severity::Info),
        ];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Github, &srcs);
        assert!(out.contains("::error file="));
        assert!(out.contains("::warning file="));
        assert!(out.contains("::notice file="));
    }

    #[test]
    fn gitlab_format_is_valid_json_array() {
        let d = vec![diag("RY040", Severity::Error)];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Gitlab, &srcs);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed[0]["description"], "msg");
        assert_eq!(parsed[0]["check_name"], "RY040");
        assert_eq!(parsed[0]["fingerprint"], "x.R:0:RY040");
        assert_eq!(parsed[0]["severity"], "major");
        assert_eq!(parsed[0]["location"]["path"], "x.R");
        assert_eq!(parsed[0]["location"]["lines"]["begin"], 1);
    }

    #[test]
    fn gitlab_format_severity_mapping() {
        let d = vec![
            diag("RY040", Severity::Error),
            diag("RY010", Severity::Warning),
            diag("RY001", Severity::Info),
        ];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Gitlab, &srcs);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed[0]["severity"], "major");
        assert_eq!(parsed[1]["severity"], "minor");
        assert_eq!(parsed[2]["severity"], "info");
    }

    #[test]
    fn junit_format_is_valid_xml_envelope() {
        let d = vec![diag("RY040", Severity::Error)];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Junit, &srcs);
        assert!(out.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(out.contains("<testsuites name=\"ry\">"));
        assert!(
            out.contains("<testsuite name=\"ry-check\" errors=\"1\" failures=\"0\" tests=\"1\">")
        );
        assert!(out.contains("<testcase name=\"RY040: x.R:1\" classname=\"x.R\">"));
        assert!(out.contains("<error message=\"msg\" type=\"RY040\">"));
        assert!(out.contains("x.R:1:1: RY040: msg"));
        assert!(out.ends_with("</testsuites>\n"));
    }

    #[test]
    fn junit_format_escapes_xml_special_chars() {
        let d = vec![Diagnostic::new(
            Severity::Error,
            Span::new(0, 1, 0, 0),
            "x.R",
            "RY040",
            "a < b & c > \"d\"",
        )];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Junit, &srcs);
        // The message= attribute must have special chars escaped.
        assert!(out.contains("message=\"a &lt; b &amp; c &gt; &quot;d&quot;\""));
        // The raw message must NOT leak into the output unescaped.
        assert!(!out.contains("a < b & c > \"d\""));
    }

    #[test]
    fn junit_format_counts_warnings_as_failures() {
        let d = vec![
            diag("RY040", Severity::Error),
            diag("RY010", Severity::Warning),
        ];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Junit, &srcs);
        assert!(out.contains("errors=\"1\" failures=\"1\" tests=\"2\""));
        assert!(out.contains("<error "));
        assert!(out.contains("<failure "));
    }

    #[test]
    fn parse_accepts_ci_formats() {
        assert_eq!(OutputFormat::parse("github"), Some(OutputFormat::Github));
        assert_eq!(OutputFormat::parse("gitlab"), Some(OutputFormat::Gitlab));
        assert_eq!(OutputFormat::parse("junit"), Some(OutputFormat::Junit));
    }

    #[test]
    fn parse_rejects_unknown() {
        assert!(OutputFormat::parse("xml").is_none());
    }

    #[test]
    fn char_column_on_non_ascii_line() {
        // `Span::col` is a BYTE column. On a non-ASCII line
        // the printed column must be the CHARACTER column, not the byte
        // column. `café_x`: bytes c(0)a(1)f(2)é(3,4)_(5)x(6); the `_` is
        // at byte col 5 but char col 4, so the 1-indexed output is 5
        // (the raw byte+1 would wrongly print 6).
        let src = "café_x\n".to_string();
        // Span pointing at `_`: start=5, col=5 (byte col).
        let d = vec![Diagnostic::new(
            Severity::Error,
            Span::new(5, 6, 0, 5),
            "x.R",
            "RY040",
            "msg",
        )];
        let mut srcs = std::collections::HashMap::new();
        srcs.insert("x.R".to_string(), src);
        let out = render(&d, OutputFormat::Concise, &srcs);
        assert!(
            out.contains("x.R:1:5: error: [RY040] msg"),
            "expected char column 5, got: {out}"
        );
        assert!(
            !out.contains("x.R:1:6:"),
            "byte column leaked into output: {out}"
        );
        // Github format uses the same conversion.
        let gh = render(&d, OutputFormat::Github, &srcs);
        assert!(gh.contains("col=5::"), "github col should be 5, got: {gh}");
    }

    #[test]
    fn char_column_falls_back_when_source_absent() {
        // No srcs entry: fall back to the raw byte column (+1) rather
        // than panicking, so the renderer degrades gracefully.
        let d = vec![Diagnostic::new(
            Severity::Error,
            Span::new(5, 6, 0, 5),
            "x.R",
            "RY040",
            "msg",
        )];
        let srcs = std::collections::HashMap::new();
        let out = render(&d, OutputFormat::Concise, &srcs);
        assert!(
            out.contains("x.R:1:6:"),
            "fallback should be byte col+1: {out}"
        );
    }

    #[test]
    fn full_format_handles_synthetic_span_on_multibyte_start_and_bom() {
        for (src, span) in [
            ("\u{FEFF}x <- 1\n", Span::new(0, 1, 0, 0)),
            ("é <- 1\n", Span::new(0, 1, 0, 0)),
            ("\u{FEFF}x <- 1\n", Span::new(1, 2, 0, 1)),
            ("é <- 1\n", Span::new(1, 2, 0, 1)),
        ] {
            let d = vec![Diagnostic::new(
                Severity::Warning,
                span,
                "x.R",
                "RY097",
                "synthetic diagnostic",
            )];
            let mut srcs = std::collections::HashMap::new();
            srcs.insert("x.R".to_string(), src.to_string());
            let out = render(&d, OutputFormat::Full, &srcs);
            assert!(out.contains("[RY097] synthetic diagnostic"), "{out}");
            assert!(out.contains('^'), "expected caret underline: {out}");
        }
    }
}
