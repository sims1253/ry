//! Machine-applicable fixes attached to diagnostics (#817).
//!
//! A diagnostic carries at most one [`Fix`], and only when the edit is
//! unique: one candidate within edit distance, no ties. Each fix is valid
//! on its own; [`apply`] never composes two fixes whose edits overlap.

use std::ops::Range;

use crate::diagnostics::Suppression;

/// Whether applying a fix preserves the program's meaning and the
/// author's intent. Only `Safe` fixes are applied by `ry check --fix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applicability {
    Safe,
    Unsafe,
}

impl Applicability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Unsafe => "unsafe",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub message: String,
    pub applicability: Applicability,
    pub edits: Vec<Edit>,
}

/// Replace the byte `range` of the file at `path` with `replacement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// Display path, in the same namespace as [`crate::Diagnostic::path`].
    pub path: String,
    pub range: Range<usize>,
    pub replacement: String,
}

impl Edit {
    /// Whether the range fits `source`: in bounds and on char boundaries.
    pub fn fits(&self, source: &str) -> bool {
        let Range { start, end } = self.range;
        start <= end
            && end <= source.len()
            && source.is_char_boundary(start)
            && source.is_char_boundary(end)
    }
}

impl crate::Checker {
    /// [`crate::Checker::emit_related`] with a fix built against the
    /// checked source and path. The fix is built only for a recorded
    /// diagnostic.
    pub(crate) fn emit_fixable(
        &mut self,
        severity: crate::Severity,
        span: ry_core::Span,
        code: &'static str,
        message: String,
        related: Vec<crate::Related>,
        fix: impl FnOnce(&str, &str) -> Option<Fix>,
    ) {
        let recorded = self.diagnostics.len();
        self.emit_related(severity, span, code, message, related);
        if self.diagnostics.len() > recorded {
            let fix = fix(&self.source, &self.path);
            if let Some(diagnostic) = self.diagnostics.last_mut() {
                diagnostic.fix = fix;
            }
        }
    }
}

/// The one distinct candidate within edit distance 2 of `name`, or
/// `None` when there is none or more than one: a fix never picks among
/// close candidates.
pub(crate) fn sole_candidate<'a>(
    name: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut close = candidates
        .into_iter()
        .filter(|candidate| *candidate != name && edit_distance(name, candidate) <= 2);
    let first = close.next()?;
    close.all(|other| other == first).then_some(first)
}

pub(crate) fn edit_distance(left: &str, right: &str) -> usize {
    let right_chars: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right_chars.len()).collect();
    for (left_index, left_char) in left.chars().enumerate() {
        let mut current = Vec::with_capacity(right_chars.len() + 1);
        current.push(left_index + 1);
        for (right_index, right_char) in right_chars.iter().enumerate() {
            let substitution = previous[right_index] + usize::from(left_char != *right_char);
            current.push(
                (current[right_index] + 1)
                    .min(previous[right_index + 1] + 1)
                    .min(substitution),
            );
        }
        previous = current;
    }
    previous[right_chars.len()]
}

/// Whether `name` is spelled with name characters only: no quotes,
/// backticks, escapes, or raw-string syntax, so its spelling is its value.
pub(crate) fn plain_name(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_alphanumeric() || c == '.' || c == '_')
}

/// Whether R parses `name` as a plain symbol, without backticks. The
/// parser decides, so reserved words and constants never qualify.
fn is_syntactic_name(name: &str) -> bool {
    use ry_core::ast::{Expr, Stmt};
    plain_name(name)
        && ry_core::RParser::new()
            .ok()
            .and_then(|mut parser| parser.parse("<fix>", name).ok())
            .is_some_and(|file| {
                file.parse_errors.is_empty()
                    && matches!(
                        file.stmts.as_slice(),
                        [Stmt::Expr(Expr::Ident { name: parsed, .. })] if parsed == name
                    )
            })
}

/// An unsafe fix renaming the name token `old` at `token` to `new`. The
/// token is a bare symbol or a `"`, `'`, or backtick quoted name; the
/// replacement keeps its spelling. `None` when the source text at `token`
/// is not exactly that token or `new` cannot be spelled the same way.
pub(crate) fn rename(
    source: &str,
    path: &str,
    token: Range<usize>,
    old: &str,
    new: &str,
    message: String,
) -> Option<Fix> {
    let text = source.get(token.clone())?;
    if old == new {
        return None;
    }
    let replacement = if text == old && is_syntactic_name(old) {
        is_syntactic_name(new).then(|| new.to_string())?
    } else {
        let quote = text
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\'' | '`'))?;
        let inner = text.strip_prefix(quote)?.strip_suffix(quote)?;
        if inner != old || new.contains(quote) || new.contains(['\\', '\r', '\0']) || new.is_empty()
        {
            return None;
        }
        format!("{quote}{new}{quote}")
    };
    Some(Fix {
        message,
        applicability: Applicability::Unsafe,
        edits: vec![Edit {
            path: path.to_string(),
            range: token,
            replacement,
        }],
    })
}

/// The byte range that deletes the comment at `comment`: with the
/// whitespace before it when it trails code, or its whole line when it
/// stands alone.
fn comment_removal(source: &str, comment: Range<usize>) -> Option<Range<usize>> {
    if !source.get(comment.clone())?.starts_with('#') {
        return None;
    }
    let line_start = source[..comment.start].rfind('\n').map_or(0, |i| i + 1);
    let before = &source[line_start..comment.start];
    let after = &source[comment.end..];
    let line_end = after.find('\n').map_or(source.len(), |i| comment.end + i);
    if !source[comment.end..line_end].trim().is_empty() {
        return None;
    }
    if before.trim().is_empty() {
        // A `#|` line below would become a leading Quarto or knitr cell
        // option once this line is gone.
        if source[line_end..].trim_start().starts_with("#|") {
            return None;
        }
        // The whole line, with its newline when it has one.
        let end = if line_end < source.len() {
            line_end + 1
        } else {
            line_end
        };
        return Some(line_start..end);
    }
    let code_end = line_start + before.trim_end_matches([' ', '\t']).len();
    // Spaces after the comment go too, so the line never ends in them; a
    // `\r` of a CRLF line ending stays.
    let trailing = &source[comment.end..line_end];
    let end = line_end - trailing.trim_start_matches([' ', '\t']).len();
    Some(code_end..end)
}

/// A fix deleting the directive comment at `comment`.
pub(crate) fn remove_directive(
    source: &str,
    path: &str,
    comment: Range<usize>,
    applicability: Applicability,
    message: &str,
) -> Option<Fix> {
    Some(Fix {
        message: message.to_string(),
        applicability,
        edits: vec![Edit {
            path: path.to_string(),
            range: comment_removal(source, comment)?,
            replacement: String::new(),
        }],
    })
}

/// A safe fix removing a leading UTF-8 byte order mark (`U+FEFF`, 3 bytes).
/// R's parser rejects a leading BOM in every execution context except
/// `parse(keep.source = TRUE)`.
pub(crate) fn remove_bom(source: &str, path: &str) -> Option<Fix> {
    if !source.starts_with('\u{feff}') {
        return None;
    }
    Some(Fix {
        message: "remove leading UTF-8 byte order mark".to_string(),
        applicability: Applicability::Safe,
        edits: vec![Edit {
            path: path.to_string(),
            range: 0..'\u{feff}'.len_utf8(),
            replacement: String::new(),
        }],
    })
}

/// An unsafe fix rewriting `x == NA` / `NA == x` to `is.na(x)` and
/// `x != NA` / `NA != x` to `!is.na(x)`. Always `Unsafe` because it
/// changes runtime semantics from `NA` to a logical TRUE/FALSE value.
pub(crate) fn compare_na(
    source: &str,
    path: &str,
    span: ry_core::Span,
    op: ry_core::ast::BinOpKind,
    other_span: ry_core::Span,
) -> Option<Fix> {
    use ry_core::ast::BinOpKind;
    let other_text = source.get(other_span.start..other_span.end)?.trim();
    if other_text.is_empty() || source.get(span.start..span.end).is_none() {
        return None;
    }
    // Preserve comments between operands (e.g. `x == # note\n NA`) while
    // still allowing `#` inside the kept operand (e.g. `"a#b" == NA`).
    let before = source.get(span.start..other_span.start)?;
    let after = source.get(other_span.end..span.end)?;
    if before.contains('#') || after.contains('#') {
        return None;
    }
    let replacement = match op {
        BinOpKind::Eq => format!("is.na({other_text})"),
        BinOpKind::Ne => format!("!is.na({other_text})"),
        _ => return None,
    };
    let message = format!("replace comparison with `{replacement}`");
    Some(Fix {
        message,
        applicability: Applicability::Unsafe,
        edits: vec![Edit {
            path: path.to_string(),
            range: span.start..span.end,
            replacement,
        }],
    })
}

/// An unsafe fix replacing `<-` with `=` for a mistyped named element
/// inside `list()`, `c()`, `data.frame()`, or `structure()`. Always
/// `Unsafe` because it removes the side-effect assignment and names the
/// element.
pub(crate) fn named_element_arrow(
    source: &str,
    path: &str,
    arg_span: ry_core::Span,
    lhs_span: ry_core::Span,
    rhs_span: ry_core::Span,
    name: &str,
) -> Option<Fix> {
    // Lowering strips outer grouping parens while retaining operand spans.
    // Rewriting `<-` to `=` inside `list(("a" <- 1))` or `list(("a") <- 1)`
    // leaves an unnamed assignment expression, so require only whitespace
    // between the argument start and the LHS token.
    let prefix = source.get(arg_span.start..lhs_span.start)?;
    if !prefix.trim().is_empty() || rhs_span.end > arg_span.end {
        return None;
    }
    let lhs_text = source.get(lhs_span.start..lhs_span.end)?;
    if lhs_text.is_empty() || lhs_text.starts_with('(') {
        return None;
    }
    let gap = source.get(lhs_span.end..rhs_span.start)?;
    let (before_arrow, after_arrow) = gap.split_once("<-")?;
    // Allow whitespace around `<-` and opening parens on a parenthesized RHS
    // (lowering strips those parens from `rhs_span`), while rejecting `)`
    // after `lhs` or comments inside the operator gap.
    if !before_arrow.trim().is_empty()
        || !after_arrow
            .bytes()
            .all(|byte| byte == b'(' || byte.is_ascii_whitespace())
    {
        return None;
    }
    let start = lhs_span.end + before_arrow.len();
    Some(Fix {
        message: format!("replace `<-` with `=` to name element `{name}`"),
        applicability: Applicability::Unsafe,
        edits: vec![Edit {
            path: path.to_string(),
            range: start..start + 2,
            replacement: "=".to_string(),
        }],
    })
}

/// A safe fix removing the unused `code` from a `# ry: ignore` code list,
/// or the whole directive when `code` is its only entry. `None` when the
/// list cannot be located exactly: a bare list followed by prose, or a
/// code listed twice.
pub(crate) fn remove_ignore_code(
    source: &str,
    path: &str,
    directive: &Suppression,
    code: &str,
) -> Option<Fix> {
    let comment = directive.span.start..directive.span.end;
    let text = source.get(comment.clone())?;
    let body = text.strip_prefix('#')?;
    let lower = body.to_ascii_lowercase();
    let marker_end = ["ry: ignore", "ry:ignore"].iter().find_map(|marker| {
        let skipped = lower.len() - lower.trim_start().len();
        lower[skipped..]
            .starts_with(marker)
            .then_some(skipped + marker.len())
    })?;
    let rest = &body[marker_end..];
    let lead = rest.len() - rest.trim_start().len();
    let trimmed = rest.trim_start();
    let list_offset = 1 + marker_end + lead;
    // Text after a bracketed list is the author's explanation.
    let mut explained = false;
    let (list, list_offset) = if let Some(inner) = trimmed.strip_prefix('[') {
        let close = inner.find(']')?;
        explained = !inner[close + 1..].trim().is_empty();
        (&inner[..close], list_offset + 1)
    } else if let Some(inner) = trimmed.strip_prefix(':') {
        (inner, list_offset + 1)
    } else {
        (trimmed, list_offset)
    };
    let mut tokens = Vec::new();
    let mut offset = 0;
    for token in list.split([',', ' ', '\t']) {
        if !token.is_empty() {
            tokens.push((offset..offset + token.len(), token));
        }
        offset += token.len() + 1;
    }
    // Every entry must be a registered rule code or slug, so bare-list
    // prose never shifts which separator an edit removes.
    if tokens
        .iter()
        .any(|(_, token)| crate::rules::resolve(token).is_none())
    {
        return None;
    }
    let mut matching = tokens.iter().enumerate().filter(|(_, (_, token))| {
        crate::rules::resolve(token).is_some_and(|rule| rule.code == code)
    });
    let (index, (_, matched_token)) = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    if tokens.len() == 1 {
        // Deleting the directive would delete its explanation too.
        if explained {
            return None;
        }
        return remove_directive(
            source,
            path,
            comment,
            Applicability::Safe,
            "remove the unused ignore directive",
        );
    }
    let relative = if index == 0 {
        tokens[0].0.start..tokens[1].0.start
    } else {
        tokens[index - 1].0.end..tokens[index].0.end
    };
    let base = comment.start + list_offset;
    Some(Fix {
        message: format!("remove `{matched_token}` from the ignore directive"),
        applicability: Applicability::Safe,
        edits: vec![Edit {
            path: path.to_string(),
            range: base + relative.start..base + relative.end,
            replacement: String::new(),
        }],
    })
}

/// The result of [`apply`].
#[derive(Debug, PartialEq, Eq)]
pub struct Applied {
    pub source: String,
    /// Fixes applied.
    pub applied: usize,
    /// Unsafe fixes among [`Self::applied`].
    pub applied_unsafe: usize,
    /// Fixes refused because an edit overlapped an earlier accepted fix
    /// or did not fit `source`.
    pub refused: usize,
}

/// Apply the edits of `fixes` that target `path` to `source`. A fix is
/// all or nothing: one whose edit does not fit `source`, overlaps an
/// accepted edit, or targets another file is refused. A fix identical to
/// an accepted one is applied once.
pub fn apply<'a>(source: &str, path: &str, fixes: impl IntoIterator<Item = &'a Fix>) -> Applied {
    let mut accepted: Vec<&Edit> = Vec::new();
    let mut accepted_fixes: Vec<&Fix> = Vec::new();
    let mut refused = 0;
    for fix in fixes {
        if accepted_fixes.iter().any(|seen| seen.edits == fix.edits) {
            continue;
        }
        let overlaps = |edit: &Edit| {
            accepted.iter().any(|other| {
                let (a, b) = (&edit.range, &other.range);
                (a.start < b.end && b.start < a.end) || a.start == b.start
            })
        };
        let usable = !fix.edits.is_empty()
            && fix.edits.iter().enumerate().all(|(index, edit)| {
                edit.path == path
                    && edit.fits(source)
                    && !overlaps(edit)
                    && fix.edits[..index].iter().all(|earlier| {
                        let (a, b) = (&edit.range, &earlier.range);
                        !(a.start < b.end && b.start < a.end) && a.start != b.start
                    })
            });
        if usable {
            accepted.extend(&fix.edits);
            accepted_fixes.push(fix);
        } else {
            refused += 1;
        }
    }
    accepted.sort_by_key(|edit| edit.range.start);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for edit in accepted {
        out.push_str(&source[cursor..edit.range.start]);
        out.push_str(&edit.replacement);
        cursor = edit.range.end;
    }
    out.push_str(&source[cursor..]);
    let applied_unsafe = accepted_fixes
        .iter()
        .filter(|fix| fix.applicability == Applicability::Unsafe)
        .count();
    Applied {
        source: out,
        applied: accepted_fixes.len(),
        applied_unsafe,
        refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sole_candidate_requires_exactly_one_candidate_in_range() {
        assert_eq!(sole_candidate("lenght", ["length", "x"]), Some("length"));
        assert_eq!(sole_candidate("unrelated", ["length", "x"]), None);
        // `dispp` is one edit from both `disp` and `displ`.
        assert_eq!(sole_candidate("dispp", ["disp", "displ", "mpg"]), None);
        // A closer candidate does not win: `disp` is also in range.
        assert_eq!(sole_candidate("displl", ["disp", "displ"]), None);
        // A repeated candidate is still one candidate.
        assert_eq!(sole_candidate("dispp", ["disp", "disp"]), Some("disp"));
    }

    #[test]
    fn rename_keeps_the_token_spelling() {
        let fix = |src: &str, token: Range<usize>, new: &str| {
            rename(src, "a.R", token, "dispp", new, String::new())
                .map(|fix| fix.edits[0].replacement.clone())
        };
        assert_eq!(fix("df$dispp", 3..8, "disp").as_deref(), Some("disp"));
        assert_eq!(
            fix("df[[\"dispp\"]]", 4..11, "disp").as_deref(),
            Some("\"disp\"")
        );
        assert_eq!(
            fix("df[['dispp']]", 4..11, "disp").as_deref(),
            Some("'disp'")
        );
        // A non-syntactic target needs quoting the bare token lacks.
        assert_eq!(fix("df$dispp", 3..8, "my col"), None);
        assert_eq!(fix("df$dispp", 3..8, "if"), None);
        assert_eq!(fix("df$dispp", 3..8, "TRUE"), None);
        assert_eq!(fix("df$dispp", 3..8, ".2x"), None);
        assert_eq!(fix("df$dispp", 3..8, ".x_2").as_deref(), Some(".x_2"));
        assert_eq!(fix("df[[\"dispp\"]]", 4..11, "a\"b"), None);
        assert_eq!(fix("df[[\"dispp\"]]", 4..11, "a\rb"), None);
        assert_eq!(fix("df$`dispp`", 3..10, "a\0b"), None);
        // The token must be exactly the reported name.
        assert_eq!(fix("df$dispx", 3..8, "disp"), None);
        assert_eq!(fix("df$dispp", 2..7, "disp"), None);
    }

    fn directive(src: &str) -> Suppression {
        let file = ry_core::RParser::new().unwrap().parse("a.R", src).unwrap();
        crate::parse_suppressions_from_comments(&file.comments, src)
            .into_iter()
            .next()
            .unwrap()
    }

    fn removed(src: &str, code: &str) -> Option<String> {
        let fix = remove_ignore_code(src, "a.R", &directive(src), code)?;
        assert_eq!(fix.applicability, Applicability::Safe);
        Some(apply(src, "a.R", [&fix]).source)
    }

    #[test]
    fn unused_ignore_codes_are_removed_with_one_separator() {
        let line = "1L == 1L";
        let cases = [
            ("# ry: ignore[RY034, RY102]", "RY034", "# ry: ignore[RY102]"),
            ("# ry: ignore[RY034, RY102]", "RY102", "# ry: ignore[RY034]"),
            (
                "# ry: ignore[ry034,RY102] why",
                "RY034",
                "# ry: ignore[RY102] why",
            ),
            (
                "# ry:ignore: RY010 RY034 RY102",
                "RY034",
                "# ry:ignore: RY010 RY102",
            ),
            ("# ry: ignore RY010, RY034", "RY034", "# ry: ignore RY010"),
        ];
        for (comment, code, expected) in cases {
            let src = format!("{line} {comment}\n");
            assert_eq!(
                removed(&src, code),
                Some(format!("{line} {expected}\n")),
                "{comment} - {code}"
            );
        }
    }

    #[test]
    fn a_sole_unused_code_removes_the_whole_directive() {
        assert_eq!(
            removed("1L == 1L  # ry: ignore[RY034]\n", "RY034").as_deref(),
            Some("1L == 1L\n")
        );
        assert_eq!(
            removed("1L == 1L  # ry: ignore[RY034]  \r\nx\n", "RY034").as_deref(),
            Some("1L == 1L\r\nx\n")
        );
        assert_eq!(
            removed("x <- 1\n  # ry: ignore[RY034]\n1L == 1L\n", "RY034").as_deref(),
            Some("x <- 1\n1L == 1L\n")
        );
    }

    #[test]
    fn ambiguous_ignore_lists_get_no_fix() {
        // Prose after a bare list, and a repeated code.
        assert_eq!(
            removed("1L == 1L # ry: ignore RY034 RY102 because\n", "RY034"),
            None
        );
        assert_eq!(
            removed("1L == 1L # ry: ignore[RY034, ry034]\n", "RY034"),
            None
        );
        // Deleting the directive would delete its explanation.
        assert_eq!(removed("1L == 1L # ry: ignore[RY034] why\n", "RY034"), None);
        // Deleting the line would promote the `#|` line to a cell option.
        assert_eq!(
            removed("# ry: ignore[RY034]\n#| eval: false\n1L == 1L\n", "RY034"),
            None
        );
    }

    fn edit(range: Range<usize>, replacement: &str) -> Fix {
        Fix {
            message: String::new(),
            applicability: Applicability::Safe,
            edits: vec![Edit {
                path: "a.R".into(),
                range,
                replacement: replacement.into(),
            }],
        }
    }

    #[test]
    fn unused_ignore_slugs_are_removed_and_duplicates_refused() {
        assert_eq!(
            removed("1L == 1L # ry: ignore[compare-na]\n", "RY034").as_deref(),
            Some("1L == 1L\n")
        );
        assert_eq!(
            removed("1L == 1L # ry: ignore[compare-na, RY102]\n", "RY034").as_deref(),
            Some("1L == 1L # ry: ignore[RY102]\n")
        );
        assert_eq!(
            removed("1L == 1L # ry: ignore[RY102, COMPARE-NA]\n", "RY034").as_deref(),
            Some("1L == 1L # ry: ignore[RY102]\n")
        );
        // Same rule spelled as both code and slug is ambiguous.
        assert_eq!(
            removed("1L == 1L # ry: ignore[RY034, compare-na]\n", "RY034"),
            None
        );
    }

    #[test]
    fn bom_fix_removes_only_leading_feff() {
        let src = "\u{feff}x <- 1\n";
        let fix = remove_bom(src, "a.R").expect("BOM should produce a fix");
        assert_eq!(fix.applicability, Applicability::Safe);
        assert_eq!(apply(src, "a.R", [&fix]).source, "x <- 1\n");
        assert!(remove_bom("x <- 1\n", "a.R").is_none());
    }

    #[test]
    fn ry034_fix_is_unsafe_and_rewrites_eq_and_ne() {
        for (src, expected) in [
            ("x == NA\n", "is.na(x)\n"),
            ("NA == x\n", "is.na(x)\n"),
            ("x != NA\n", "!is.na(x)\n"),
            ("NA != x\n", "!is.na(x)\n"),
            ("df$col == NA\n", "is.na(df$col)\n"),
            ("\"a#b\" == NA\n", "is.na(\"a#b\")\n"),
        ] {
            let file = ry_core::RParser::new().unwrap().parse("a.R", src).unwrap();
            let mut checker = crate::Checker::new("a.R");
            checker.check(&file);
            let diag = checker
                .take_diagnostics()
                .into_iter()
                .find(|d| d.code == "RY034")
                .unwrap_or_else(|| panic!("expected RY034 for {src}"));
            let fix = diag.fix.expect("RY034 should attach an unsafe fix");
            assert_eq!(fix.applicability, Applicability::Unsafe, "{src}");
            assert_eq!(apply(src, "a.R", [&fix]).source, expected, "{src}");
        }
        // `NA == NA` has no unambiguous operand to pass to `is.na()`, and
        // comments between operands must not be deleted.
        for src in ["NA == NA\n", "x == # note\n NA\n"] {
            let file = ry_core::RParser::new().unwrap().parse("a.R", src).unwrap();
            let mut checker = crate::Checker::new("a.R");
            checker.check(&file);
            let diag = checker
                .take_diagnostics()
                .into_iter()
                .find(|d| d.code == "RY034")
                .unwrap_or_else(|| panic!("expected RY034 for {src}"));
            assert!(diag.fix.is_none(), "expected no fix for {src}: {diag:?}");
        }
    }

    #[test]
    fn ry102_fix_is_unsafe_and_replaces_arrow_with_equals() {
        for (src, expected) in [
            ("list(\"a\" <- 1)\n", "list(\"a\" = 1)\n"),
            ("list(a <- 1, b = 2)\n", "list(a = 1, b = 2)\n"),
            ("list(\"a\" <- (1 + 2))\n", "list(\"a\" = (1 + 2))\n"),
        ] {
            let file = ry_core::RParser::new().unwrap().parse("a.R", src).unwrap();
            let mut checker = crate::Checker::new("a.R");
            checker.check(&file);
            let diag = checker
                .take_diagnostics()
                .into_iter()
                .find(|d| d.code == "RY102")
                .unwrap_or_else(|| panic!("expected RY102 for {src}"));
            let fix = diag.fix.expect("RY102 should attach an unsafe fix");
            assert_eq!(fix.applicability, Applicability::Unsafe, "{src}");
            assert_eq!(apply(src, "a.R", [&fix]).source, expected, "{src}");
        }

        // Grouped assignments still assign inside `(...)` when `<-` becomes
        // `=`, so RY102 must report without offering a fix.
        for src in [
            "list((\"a\" <- 1))\n",
            "list(((a <- 1)), b = 2)\n",
            "list((\"a\") <- 1)\n",
        ] {
            let file = ry_core::RParser::new().unwrap().parse("a.R", src).unwrap();
            let mut checker = crate::Checker::new("a.R");
            checker.check(&file);
            let diag = checker
                .take_diagnostics()
                .into_iter()
                .find(|d| d.code == "RY102")
                .unwrap_or_else(|| panic!("expected RY102 for {src}"));
            assert!(
                diag.fix.is_none(),
                "expected no RY102 fix for grouped assignment {src}, got {:?}",
                diag.fix
            );
        }
    }

    #[test]
    fn apply_refuses_overlapping_and_misfit_edits() {
        let src = "abcdef";
        let fixes = [
            edit(0..2, "X"),
            edit(1..3, "Y"),
            edit(4..4, "Z"),
            edit(4..4, "W"),
            edit(0..2, "X"),
            edit(5..9, ""),
        ];
        let applied = apply(src, "a.R", &fixes);
        assert_eq!(
            applied,
            Applied {
                source: "XcdZef".into(),
                applied: 2,
                applied_unsafe: 0,
                refused: 3
            }
        );
        let other = Fix {
            edits: vec![Edit {
                path: "b.R".into(),
                ..edit(0..1, "").edits[0].clone()
            }],
            ..edit(0..1, "")
        };
        assert_eq!(apply(src, "a.R", [&other]).refused, 1);
    }
}
