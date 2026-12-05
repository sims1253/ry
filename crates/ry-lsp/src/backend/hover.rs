//! Hover: the type ry inferred for an identifier at that use, or what a
//! call head resolves to. Both come from the cached per-document analysis
//! that also serves inlay hints.

use super::*;
use crate::positions::{byte_offset_to_position, position_to_byte_offset};
use ry_checker::{
    CallFact, CalleeOrigin, OpacityReason, ReadFact, S3Dispatch, S3Method, TypeOrigin, UseFact,
};
use ry_core::Span;
use ry_core::declarations::DeclaredSignature;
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
        hover_in_text(
            text,
            &analysis.uses,
            position.position,
            |source, definition| self.definition_line(&path, text, source, definition),
        )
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

fn hover_in_text(
    text: &str,
    uses: &ry_checker::UseFacts,
    position: Position,
    locate: impl Fn(&str, Span) -> String,
) -> Option<Hover> {
    let offset = position_to_byte_offset(text, position.line, position.character)?;
    let (span, markdown) = match uses.at(offset)? {
        UseFact::Read(span, read) => (span, read_markdown(text.get(span.start..span.end)?, read)),
        UseFact::Call(span, call) => (span, call_markdown(call, locate)),
    };
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: markdown,
        }),
        range: Some(span_range(text, span)),
    })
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

/// Short provenance sentence for an identifier read.
fn read_origin_line(origin: TypeOrigin) -> &'static str {
    match origin {
        TypeOrigin::Inferred => "Inferred.",
        TypeOrigin::Contract => "Declared (contract).",
        TypeOrigin::Stub => "Declared (stub).",
        TypeOrigin::Mixed => "Declared and inferred.",
    }
}

/// Short parenthetical provenance tag for a call result.
fn call_origin_tag(origin: TypeOrigin) -> &'static str {
    match origin {
        TypeOrigin::Inferred => "inferred",
        TypeOrigin::Contract => "declared, contract",
        TypeOrigin::Stub => "declared, stub",
        TypeOrigin::Mixed => "declared and inferred",
    }
}

/// Concise summary of an adopted declaration contract on a callee.
fn contract_markdown(signature: &DeclaredSignature) -> Option<String> {
    let mut parts = Vec::new();
    for param in &signature.parameters {
        if let Some(constraint) = &param.constraint {
            let text = constraint
                .canonical()
                .expect("selected declaration is canonical");
            parts.push(format!("{}: {text}", param.name));
        }
    }
    let ret = signature.return_constraint.as_ref().map(|constraint| {
        constraint
            .canonical()
            .expect("selected declaration is canonical")
    });
    if parts.is_empty() && ret.is_none() {
        return None;
    }
    let summary = match ret {
        Some(ret) if parts.is_empty() => format!("-> {ret}"),
        Some(ret) => format!("({}) -> {ret}", parts.join(", ")),
        None => format!("({})", parts.join(", ")),
    };
    Some(format!("Declared contract: {}.", inline_code(&summary)))
}

/// The facts beyond the compact label, when there are more.
fn details(ty: &RType, origin: TypeOrigin) -> Option<String> {
    let compact = compact_hint(ty);
    let expanded = expanded_type(ty);
    (expanded.text != compact.text || compact.truncated).then(|| {
        let heading = match origin {
            TypeOrigin::Inferred => "Inferred facts",
            TypeOrigin::Contract | TypeOrigin::Stub => "Declared facts",
            TypeOrigin::Mixed => "Type facts",
        };
        let mut details = format!("{heading}: {}", inline_code(&expanded.text));
        if expanded.truncated {
            details
                .push_str("\n\nExpanded view truncated; use `ry dump-facts` for structured facts.");
        }
        details
    })
}

fn read_markdown(name: &str, read: &ReadFact) -> String {
    if read.ty.mode.is_unknown() {
        return format!(
            "{}\n\nry has no type for {} here.",
            r_block(&format!("{name}: unknown")),
            inline_code(name)
        );
    }
    let mut markdown = format!(
        "{}\n\n{}",
        r_block(&format!("{name}: {}", compact_hint(&read.ty).text)),
        read_origin_line(read.origin),
    );
    if let Some(details) = details(&read.ty, read.origin) {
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
            "Result here: {} ({}).",
            inline_code(&compact_hint(&call.result).text),
            call_origin_tag(call.result_origin),
        )
    };
    let mut markdown = format!("{}\n\n{origin}", r_block(&signature));
    if let Some(contract) = call.declared_contract.as_ref().and_then(contract_markdown) {
        markdown.push_str("\n\n");
        markdown.push_str(&contract);
    }
    if let Some(dispatch) = &call.dispatch {
        markdown.push_str("\n\n");
        markdown.push_str(&dispatch_markdown(dispatch, &locate));
    }
    markdown.push_str("\n\n");
    markdown.push_str(&result);
    if !call.result.mode.is_unknown()
        && let Some(details) = details(&call.result, call.result_origin)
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
            result_origin: TypeOrigin::Inferred,
            declared_contract: None,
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
        let md = read_markdown(
            "`my var`",
            &ReadFact {
                ty: RType::unknown(),
                origin: TypeOrigin::Inferred,
            },
        );
        assert!(
            md.contains("ry has no type for `` `my var` `` here."),
            "{md}"
        );
    }

    #[test]
    fn read_markdown_marks_declared_and_inferred_origins() {
        use ry_core::types::Mode;
        for (origin, expected) in [
            (TypeOrigin::Inferred, "Inferred."),
            (TypeOrigin::Contract, "Declared (contract)."),
            (TypeOrigin::Stub, "Declared (stub)."),
            (TypeOrigin::Mixed, "Declared and inferred."),
        ] {
            let md = read_markdown(
                "x",
                &ReadFact {
                    ty: RType::scalar(Mode::Integer),
                    origin,
                },
            );
            assert!(md.contains(expected), "{origin:?}: {md}");
        }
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
            result_origin: TypeOrigin::Inferred,
            declared_contract: None,
            opacity: None,
            dispatch: None,
        };
        let md = call_markdown(&call, |_, _| String::new());
        assert!(md.contains("Result here: `"), "{md}");
        assert!(md.contains("(inferred)."), "{md}");
        assert!(md.contains("Inferred facts: `"), "{md}");
        assert!(md.contains("\"field4\""), "{md}");
    }

    /// Walk every `.R`/`.r` file under `crates/ry-checker/testdata/` (including
    /// vendored packages), plus synthetic UTF-16 and `.Rmd`/`.qmd` report
    /// samples, and request hover at every lexical identifier with a per-request
    /// deadline enforced from the test thread. Fails on a panic, a timeout, an
    /// unreadable/unparseable file, or an out-of-range hover result.
    #[test]
    fn hover_robustness_over_corpus() {
        use ry_core::ast::Expr;
        use ry_core::walk::{AstNode, Descend, Walk, walk_expr, walk_stmts};
        use std::ops::ControlFlow;
        use std::sync::mpsc;
        use std::time::Duration;

        let per_request_budget = std::env::var("RY_HOVER_TEST_BUDGET_MS")
            .ok()
            .and_then(|ms| ms.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(250));

        struct HoverRequest {
            source: Arc<str>,
            uses: Arc<ry_checker::UseFacts>,
            position: Position,
        }

        let (req_tx, req_rx) = mpsc::channel::<HoverRequest>();
        let (rep_tx, rep_rx) = mpsc::channel::<Option<Hover>>();
        let worker = std::thread::spawn(move || {
            while let Ok(req) = req_rx.recv() {
                let hovered = hover_in_text(&req.source, &req.uses, req.position, |src, def| {
                    let line = byte_offset_to_position(&req.source, def.start).line + 1;
                    format!("{src}:{line}")
                });
                if rep_tx.send(hovered).is_err() {
                    break;
                }
            }
        });

        let run_hover = |source: &Arc<str>,
                         uses: &Arc<ry_checker::UseFacts>,
                         path: &str,
                         pos: Position|
         -> Option<Hover> {
            req_tx
                .send(HoverRequest {
                    source: Arc::clone(source),
                    uses: Arc::clone(uses),
                    position: pos,
                })
                .expect("hover worker exited unexpectedly");
            match rep_rx.recv_timeout(per_request_budget) {
                Ok(hovered) => hovered,
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "hover at {path}:{}:{} timed out after {per_request_budget:?}",
                    pos.line + 1,
                    pos.character,
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => panic!(
                    "hover worker panicked at {path}:{}:{}",
                    pos.line + 1,
                    pos.character,
                ),
            }
        };

        fn collect_r_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_else(|e| panic!("read_dir entry {}: {e}", dir.display()));
            entries.sort_by_key(|entry| entry.path());
            for entry in entries {
                let path = entry.path();
                if path.is_dir() {
                    collect_r_files(&path, out);
                } else if path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("r"))
                {
                    out.push(path);
                }
            }
        }

        fn collect_tree_identifiers(root: ry_core::Node<'_>, source_len: usize) -> Vec<Span> {
            let mut spans = Vec::new();
            let mut cursor = root.walk();
            loop {
                let node = cursor.node();
                if node.kind() == "identifier" {
                    let start = node.start_byte();
                    let end = node.end_byte();
                    if start < end && end <= source_len {
                        spans.push(Span::new(start, end, 0, 0));
                    }
                }
                if cursor.goto_first_child() {
                    continue;
                }
                while !cursor.goto_next_sibling() {
                    if !cursor.goto_parent() {
                        return spans;
                    }
                }
            }
        }

        fn collect_ast_identifiers(stmts: &[ry_core::ast::Stmt], source_len: usize) -> Vec<Span> {
            let mut spans = Vec::new();
            let mut push_expr = |expr: &Expr| {
                let _ = walk_expr(expr, Walk::ALL, |node, _| {
                    match node {
                        AstNode::Expr(Expr::Ident { span, .. })
                            if span.start < span.end && span.end <= source_len =>
                        {
                            spans.push(*span);
                        }
                        AstNode::Expr(Expr::Function { params, .. }) => {
                            for param in params {
                                if let Some(default) = &param.default {
                                    let _ = walk_expr(default, Walk::ALL, |inner, _| {
                                        if let AstNode::Expr(Expr::Ident { span, .. }) = inner
                                            && span.start < span.end
                                            && span.end <= source_len
                                        {
                                            spans.push(*span);
                                        }
                                        ControlFlow::<(), Descend>::Continue(Descend::Into)
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                    ControlFlow::<(), Descend>::Continue(Descend::Into)
                });
            };
            let _ = walk_stmts(stmts, Walk::ALL, |node, _| {
                match node {
                    AstNode::Expr(expr) => push_expr(expr),
                    AstNode::Stmt(ry_core::ast::Stmt::FunctionDef { params, .. }) => {
                        for param in params {
                            if let Some(default) = &param.default {
                                push_expr(default);
                            }
                        }
                    }
                    _ => {}
                }
                ControlFlow::<(), Descend>::Continue(Descend::Into)
            });
            spans
        }

        let check_document = |parser: &mut ry_core::RParser,
                              path: &str,
                              source: &str|
         -> (usize, Arc<str>, Arc<ry_checker::UseFacts>) {
            let (file, tree) =
                ry_workspace::reports::parse_source_with_tree(parser, path, source, None)
                    .unwrap_or_else(|err| panic!("unexpected parse error in {path}: {err}"));
            let mut checker = ry_checker::Checker::new(path);
            checker.enable_use_capture();
            checker.check(&file);
            let uses = Arc::new(checker.take_use_facts());
            let source_arc: Arc<str> = Arc::from(source);

            let mut spans = match tree {
                Some(tree) => collect_tree_identifiers(tree.root_node(), source.len()),
                None => collect_ast_identifiers(&file.stmts, source.len()),
            };
            spans.sort_by_key(|s| (s.start, s.end));
            spans.dedup();

            let mut line_starts = vec![0usize];
            for (idx, b) in source.bytes().enumerate() {
                if b == b'\n' {
                    line_starts.push(idx + 1);
                }
            }
            let offset_to_pos = |offset: usize| -> Position {
                let offset = offset.min(source.len());
                let line = line_starts
                    .partition_point(|&start| start <= offset)
                    .saturating_sub(1);
                let line_start = line_starts[line];
                let character = source[line_start..offset]
                    .chars()
                    .map(|c| c.len_utf16() as u32)
                    .sum();
                Position {
                    line: line as u32,
                    character,
                }
            };
            let pos_to_offset = |line: u32, character: u32| -> Option<usize> {
                let line_idx = line as usize;
                let &line_start = line_starts.get(line_idx)?;
                let line_end = line_starts
                    .get(line_idx + 1)
                    .map_or(source.len(), |&next| next.saturating_sub(1));
                let slice = &source[line_start..line_end];
                let mut utf16 = 0u32;
                for (rel, ch) in slice.char_indices() {
                    if utf16 == character {
                        return Some(line_start + rel);
                    }
                    utf16 += ch.len_utf16() as u32;
                    if utf16 > character {
                        return None;
                    }
                }
                (utf16 == character).then_some(line_end)
            };

            let mut checked = 0usize;
            for span in spans {
                let pos = offset_to_pos(span.start);
                let hovered = run_hover(&source_arc, &uses, path, pos);
                if let Some(hover) = hovered {
                    match &hover.contents {
                        HoverContents::Markup(content) => {
                            assert!(
                                !content.value.is_empty(),
                                "empty hover markdown at {path}:{}:{}",
                                pos.line + 1,
                                pos.character,
                            );
                        }
                        other => panic!("unexpected hover contents at {path}: {other:?}"),
                    }
                    let range = hover
                        .range
                        .unwrap_or_else(|| panic!("missing hover range at {path}"));
                    let start_byte = pos_to_offset(range.start.line, range.start.character)
                        .unwrap_or_else(|| panic!("out-of-range hover start {range:?} in {path}"));
                    let end_byte = pos_to_offset(range.end.line, range.end.character)
                        .unwrap_or_else(|| panic!("out-of-range hover end {range:?} in {path}"));
                    assert!(
                        start_byte <= end_byte && end_byte <= source.len(),
                        "invalid hover byte range {start_byte}..{end_byte} (len {}) in {path}",
                        source.len(),
                    );
                    assert!(
                        start_byte <= span.start && span.start < end_byte,
                        "hover range {start_byte}..{end_byte} does not cover queried offset {} in {path}",
                        span.start,
                    );
                }
                checked += 1;
            }
            (checked, source_arc, uses)
        };

        // Cross-crate corpus dependency: walks every `.R`/`.r` fixture under
        // `crates/ry-checker/testdata` (if that directory moves, update here).
        let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ry-checker/testdata");
        let mut files = Vec::new();
        collect_r_files(&corpus_dir, &mut files);
        assert!(
            files.len() > 100,
            "expected corpus files in {}, found {}",
            corpus_dir.display(),
            files.len()
        );

        let mut parser = ry_core::RParser::new().unwrap();
        let mut total_identifiers = 0usize;
        for file in &files {
            let source = std::fs::read_to_string(file)
                .unwrap_or_else(|e| panic!("failed to read corpus file {}: {e}", file.display()));
            let display = file.to_string_lossy();
            let (checked, _, _) = check_document(&mut parser, &display, &source);
            total_identifiers += checked;
        }

        // Exercise non-ASCII / astral UTF-16 identifiers and verify literal UTF-16 positions.
        // Line 0: "# 😀 heading"
        // Line 1: "café <- \"😀\""
        // Line 2: "`🚀 var` <- paste0(café, \"é\")"  (`café` at UTF-16 cols 19..23)
        // Line 3: "res <- nchar(`🚀 var`)"           (`nchar` at UTF-16 cols 7..12)
        let utf16_sample = "\
# 😀 heading
café <- \"😀\"
`🚀 var` <- paste0(café, \"é\")
res <- nchar(`🚀 var`)
";
        let (checked, utf16_src, utf16_uses) = check_document(&mut parser, "utf16.R", utf16_sample);
        total_identifiers += checked;
        let utf16_hover = run_hover(&utf16_src, &utf16_uses, "utf16.R", Position::new(2, 19))
            .expect("expected hover on UTF-16 identifier `café`");
        assert_eq!(
            utf16_hover.range,
            Some(Range::new(Position::new(2, 19), Position::new(2, 23)))
        );
        match utf16_hover.contents {
            HoverContents::Markup(content) => {
                assert!(
                    content.value.contains("café: character<len=1>"),
                    "{}",
                    content.value
                );
            }
            other => panic!("unexpected hover contents: {other:?}"),
        }

        // Exercise .Rmd and .qmd report chunks and verify literal UTF-16 positions.
        // Line 7: "x <- 1L"
        // Line 8: "y <- paste0(\"😀\", as.character(x))"  (`x` at UTF-16 cols 31..32)
        // Line 14: "z <- nchar(y)"                        (`nchar` at UTF-16 cols 5..10)
        let report_sample = "\
---
title: \"😀 Report\"
---

Intro text with 😀 emoji.

```{r setup}
x <- 1L
y <- paste0(\"😀\", as.character(x))
```

More prose.

```{r next}
z <- nchar(y)
```
";
        for report_name in ["sample.Rmd", "sample.qmd"] {
            let (checked, report_src, report_uses) =
                check_document(&mut parser, report_name, report_sample);
            total_identifiers += checked;
            let x_hover = run_hover(&report_src, &report_uses, report_name, Position::new(8, 31))
                .unwrap_or_else(|| panic!("expected hover on `x` in {report_name}"));
            assert_eq!(
                x_hover.range,
                Some(Range::new(Position::new(8, 31), Position::new(8, 32)))
            );
            match x_hover.contents {
                HoverContents::Markup(content) => {
                    assert!(
                        content.value.contains("x: integer<len=1>"),
                        "{report_name}: {}",
                        content.value
                    );
                }
                other => panic!("unexpected hover contents: {other:?}"),
            }
            let nchar_hover =
                run_hover(&report_src, &report_uses, report_name, Position::new(14, 5))
                    .unwrap_or_else(|| panic!("expected hover on `nchar` in {report_name}"));
            assert_eq!(
                nchar_hover.range,
                Some(Range::new(Position::new(14, 5), Position::new(14, 10)))
            );
            match nchar_hover.contents {
                HoverContents::Markup(content) => {
                    assert!(
                        content.value.contains("(declared, stub)."),
                        "{report_name}: {}",
                        content.value
                    );
                }
                other => panic!("unexpected hover contents: {other:?}"),
            }
        }

        drop(req_tx);
        worker.join().expect("hover worker thread panicked");

        assert!(
            total_identifiers > 1_000,
            "expected to hover > 1000 corpus identifiers, saw {total_identifiers}"
        );
    }
}
