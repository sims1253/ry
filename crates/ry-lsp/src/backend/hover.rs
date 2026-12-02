//! Hover: the type ry inferred for an identifier at that use, or what a
//! call head resolves to. Both come from the cached per-document analysis
//! that also serves inlay hints.

use super::*;
use crate::positions::{byte_offset_to_position, position_to_byte_offset};
use ry_checker::{CallFact, CalleeOrigin, OpacityReason, UseFact};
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
                let definition = self.definition_line(&path, text, &call.callee);
                (span, call_markdown(call, definition.as_deref()))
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

    /// `path:line` of a project callee's definition, relative to its
    /// workspace folder when it has one.
    fn definition_line(&self, path: &str, text: &str, callee: &CalleeOrigin) -> Option<String> {
        let CalleeOrigin::Project {
            path: source,
            definition,
        } = callee
        else {
            return None;
        };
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
            .map_or_else(|| source.clone(), |relative| relative.display().to_string());
        Some(match source_text {
            Some(source_text) => {
                let line = byte_offset_to_position(source_text, definition.start).line + 1;
                format!("{shown}:{line}")
            }
            None => shown,
        })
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

/// The facts beyond the compact label, when there are more.
fn details(ty: &RType) -> Option<String> {
    let compact = compact_hint(ty);
    let expanded = expanded_type(ty);
    (expanded.text != compact.text || compact.truncated).then(|| {
        let mut details = format!("Inferred facts: `{}`", expanded.text);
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
            "{}\n\nry has no type for `{name}` here.",
            r_block(&format!("{name}: unknown"))
        );
    }
    let mut markdown = r_block(&format!("{name}: {}", compact_hint(ty).text));
    if let Some(details) = details(ty) {
        markdown.push_str("\n\n");
        markdown.push_str(&details);
    }
    markdown
}

fn call_markdown(call: &CallFact, definition: Option<&str>) -> String {
    let signature = match &call.params {
        Some(params) => format!("{}({})", call.name, params.join(", ")),
        None => format!("{}(...)", call.name),
    };
    let origin = match &call.callee {
        CalleeOrigin::Project { .. } => match definition {
            Some(definition) => format!("Project function defined at `{definition}`."),
            None => "Project function.".to_owned(),
        },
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
        format!("Result here: `{}`.", compact_hint(&call.result).text)
    };
    format!("{}\n\n{origin}\n\n{result}", r_block(&signature))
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
            let markdown = call_markdown(&opaque_call(reason), None);
            assert!(
                markdown.ends_with(&format!("Result here: unknown, because {text}.")),
                "{markdown}"
            );
        }
    }
}
