//! Hover: the type ry inferred for an identifier at that use, or what a
//! call head resolves to. Both come from the cached per-document analysis
//! that also serves inlay hints.

use super::*;
use crate::positions::{byte_offset_to_position, position_to_byte_offset};
use ry_checker::{CallFact, CalleeOrigin, OpacityReason, S3Dispatch, S3Method, UseFact};
use ry_core::Span;
use ry_core::presentation::{compact_hint, expanded_type};
use ry_core::types::RType;

impl Backend {
    pub(super) fn hover(&self, params: HoverParams) -> Option<Hover> {
        let position = params.text_document_position_params;
        let path = uri_to_path(&position.text_document.uri);
        if lock(&self.state).analysis_disabled(&path) {
            return None;
        }
        let analysis = self.analysis_for(&path)?;
        // Map through the text the analysis checked: an edit may land
        // between the analysis and this read, and the facts describe the
        // older text until the client asks again.
        let text = analysis.text.as_str();
        let offset =
            position_to_byte_offset(text, position.position.line, position.position.character)?;
        let (span, markdown) = match analysis.uses.at(offset)? {
            UseFact::Read(span, ty) => (span, read_markdown(text.get(span.start..span.end)?, ty)),
            UseFact::Call(span, call) => {
                let locate = |source: &str, definition: Span| {
                    self.definition_line(&path, text, source, definition)
                };
                (span, call_markdown(call, locate))
            }
        };
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: markdown,
            }),
            range: Some(span_range(text, span)),
        })
    }

    /// `source:line` of a definition at `definition` in `source`, relative
    /// to its workspace folder when it has one. `text` is the hovered
    /// document `path` as analysed.
    fn definition_line(&self, path: &str, text: &str, source: &str, definition: Span) -> String {
        let state = lock(&self.state);
        let source_text = if source == path {
            Some(text)
        } else {
            state
                .docs
                .active(source)
                .map(|doc| doc.text.as_str())
                .or_else(|| {
                    state
                        .disk_files
                        .get(source)
                        .map(|file| file.source.as_str())
                })
        };
        let shown = state
            .folder_context_for_path(source)
            .and_then(|ctx| Path::new(source).strip_prefix(&ctx.root).ok())
            .map_or_else(
                || source.to_owned(),
                |relative| relative.display().to_string(),
            );
        match source_text {
            Some(source_text) => {
                let line = byte_offset_to_position(source_text, definition.start).line + 1;
                format!("{shown}:{line}")
            }
            None => shown,
        }
    }
}

fn span_range(text: &str, span: Span) -> Range {
    Range {
        start: byte_offset_to_position(text, span.start),
        end: byte_offset_to_position(text, span.end),
    }
}

/// A fenced R block with `code`.
fn r_block(code: &str) -> String {
    format!("```r\n{code}\n```")
}

/// Wrap `code` in a CommonMark inline code span, using a backtick fence
/// longer than any backtick run inside `code` and padding with spaces when
/// `code` starts or ends with a backtick (or wraps non-space in spaces).
fn inline_code(code: &str) -> String {
    let mut max_run = 0usize;
    let mut run = 0usize;
    for byte in code.bytes() {
        if byte == b'`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(max_run + 1);
    let needs_pad = code.starts_with('`')
        || code.ends_with('`')
        || (code.starts_with(' ') && code.ends_with(' ') && code.bytes().any(|b| b != b' '));
    if needs_pad {
        format!("{fence} {code} {fence}")
    } else {
        format!("{fence}{code}{fence}")
    }
}

/// The facts beyond the compact label, when there are more.
fn details(ty: &RType) -> Option<String> {
    let compact = compact_hint(ty);
    let expanded = expanded_type(ty);
    (expanded.text != compact.text || compact.truncated).then(|| {
        let mut details = format!("Inferred facts: {}", inline_code(&expanded.text));
        if expanded.truncated {
            details
                .push_str("\n\nExpanded view truncated; use `ry dump-facts` for structured facts.");
        }
        details
    })
}

fn read_markdown(name: &str, ty: &RType) -> String {
    if ty.mode.is_unknown() {
        return format!(
            "{}\n\nry has no type for {} here.",
            r_block(&format!("{name}: unknown")),
            inline_code(name)
        );
    }
    let mut markdown = r_block(&format!("{name}: {}", compact_hint(ty).text));
    if let Some(details) = details(ty) {
        markdown.push_str("\n\n");
        markdown.push_str(&details);
    }
    markdown
}

/// Candidate methods listed before the rest are summarized.
const SHOWN_CANDIDATES: usize = 8;

/// `locate` renders a definition site as `path:line`.
fn call_markdown(call: &CallFact, locate: impl Fn(&str, Span) -> String) -> String {
    let signature = match &call.params {
        Some(params) => format!("{}({})", call.name, params.join(", ")),
        None => format!("{}(...)", call.name),
    };
    let origin = match &call.callee {
        CalleeOrigin::Project { path, definition } => {
            format!(
                "Project function defined at `{}`.",
                locate(path, *definition)
            )
        }
        CalleeOrigin::Package { package, version } => {
            let package = package.as_deref().map_or_else(
                || "the base R stubs".to_owned(),
                |package| format!("package `{package}`"),
            );
            if version.is_empty() {
                format!("From {package}.")
            } else {
                format!("From {package} (stub {version}).")
            }
        }
        CalleeOrigin::Local => {
            "A local binding that may be a function; ry treats it as opaque.".to_owned()
        }
        CalleeOrigin::Unknown => "ry does not know this function.".to_owned(),
    };
    let result = if call.result.mode.is_unknown() {
        match call.opacity {
            Some(reason) => format!("Result here: unknown, because {}.", opacity_text(reason)),
            None => "Result here: unknown.".to_owned(),
        }
    } else {
        format!(
            "Result here: {}.",
            inline_code(&compact_hint(&call.result).text)
        )
    };
    let mut markdown = format!("{}\n\n{origin}", r_block(&signature));
    if let Some(dispatch) = &call.dispatch {
        markdown.push_str("\n\n");
        markdown.push_str(&dispatch_markdown(dispatch, &locate));
    }
    markdown.push_str("\n\n");
    markdown.push_str(&result);
    if !call.result.mode.is_unknown()
        && let Some(details) = details(&call.result)
    {
        markdown.push_str("\n\n");
        markdown.push_str(&details);
    }
    markdown
}

/// What S3 dispatch selects among the project's methods.
fn dispatch_markdown(dispatch: &S3Dispatch, locate: &impl Fn(&str, Span) -> String) -> String {
    let render = |method: &S3Method| match &method.definition {
        Some((path, span)) => format!(
            "{} at {}",
            inline_code(&method.name),
            inline_code(&locate(path, *span))
        ),
        None => inline_code(&method.name),
    };
    match dispatch {
        S3Dispatch::Method(selected) => format!("Dispatches to {}.", render(selected)),
        S3Dispatch::Candidates(candidates) => {
            let mut text =
                "ry does not know the receiver's class. The project's methods for this generic or its group generic:"
                    .to_owned();
            for candidate in candidates.iter().take(SHOWN_CANDIDATES) {
                text.push_str("\n- ");
                text.push_str(&render(candidate));
            }
            if candidates.len() > SHOWN_CANDIDATES {
                text.push_str(&format!(
                    "\n- and {} more",
                    candidates.len() - SHOWN_CANDIDATES
                ));
            }
            text
        }
    }
}

/// Why an opaque call result is unknown, completing "because ...".
fn opacity_text(reason: OpacityReason) -> &'static str {
    match reason {
        OpacityReason::NoStub => "no stub or definition covers this function",
        OpacityReason::ImportWithoutStub => "it is a `NAMESPACE` import that no stub covers",
        OpacityReason::S3UnknownClass => "S3 dispatch is on a value of unknown class",
        OpacityReason::S4Uncertain => "ry cannot determine which S4 method applies",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opaque_call(opacity: OpacityReason) -> CallFact {
        CallFact {
            name: "f".to_owned(),
            callee: CalleeOrigin::Unknown,
            params: None,
            result: RType::unknown(),
            opacity: Some(opacity),
            dispatch: None,
        }
    }

    #[test]
    fn every_opacity_reason_completes_the_result_sentence() {
        let expected = [
            (
                OpacityReason::NoStub,
                "no stub or definition covers this function",
            ),
            (
                OpacityReason::ImportWithoutStub,
                "it is a `NAMESPACE` import that no stub covers",
            ),
            (
                OpacityReason::S3UnknownClass,
                "S3 dispatch is on a value of unknown class",
            ),
            (
                OpacityReason::S4Uncertain,
                "ry cannot determine which S4 method applies",
            ),
        ];
        assert_eq!(expected.len(), OpacityReason::ALL.len());
        for (reason, text) in expected {
            let markdown = call_markdown(&opaque_call(reason), |_, _| String::new());
            assert!(
                markdown.ends_with(&format!("Result here: unknown, because {text}.")),
                "{markdown}"
            );
        }
    }

    #[test]
    fn a_long_candidate_list_is_cut_with_a_count() {
        let candidates = (0..SHOWN_CANDIDATES + 3)
            .map(|index| S3Method {
                name: format!("print.c{index}"),
                definition: None,
            })
            .collect();
        let text = dispatch_markdown(&S3Dispatch::Candidates(candidates), &|_, _| String::new());
        assert_eq!(
            text.matches("\n- `print.c").count(),
            SHOWN_CANDIDATES,
            "{text}"
        );
        assert!(text.ends_with("\n- and 3 more"), "{text}");
    }

    #[test]
    fn backticked_identifier_in_read_markdown_uses_safe_code_fence() {
        let md = read_markdown("`my var`", &RType::unknown());
        assert!(
            md.contains("ry has no type for `` `my var` `` here."),
            "{md}"
        );
    }

    #[test]
    fn call_markdown_includes_details_when_compact_result_is_truncated() {
        use ry_core::types::{ColumnSchema, Length, Mode};
        let columns: Vec<_> = (0..5)
            .map(|i| (format!("field{i}"), RType::scalar(Mode::Integer)))
            .collect();
        let result =
            RType::new(Mode::List, Length::Known(5)).with_columns(Arc::new(ColumnSchema {
                columns,
                complete: true,
                locally_constructed: false,
            }));
        let call = CallFact {
            name: "make_list".to_owned(),
            callee: CalleeOrigin::Local,
            params: Some(vec![]),
            result,
            opacity: None,
            dispatch: None,
        };
        let md = call_markdown(&call, |_, _| String::new());
        assert!(md.contains("Result here: `"), "{md}");
        assert!(md.contains("Inferred facts: `"), "{md}");
        assert!(md.contains("\"field4\""), "{md}");
    }
}
