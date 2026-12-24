//! Static reader for the audited typehint 0.1.0 `#|` convention.
//!
//! Comments are lexical parser tokens, not strings or evaluated R code. The
//! reader only creates records for explicitly scoped, named functions with
//! braced bodies. Unsupported clauses remain attached residuals; they cannot
//! authorize entry assumptions in the declaration checker.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::path::Path;

use ry_config::config::ScopedPaths;
use ry_core::Span;
use ry_core::ast::{Expr, FunctionBody, SourceFile, Stmt};
use ry_core::declarations::{
    AssignmentSemantics, DeclarationRecord, DeclarationSource, DeclarationTarget,
    DeclaredParameter, DeclaredSignature, EvaluationSemantics, EvidenceUse, ParameterForm,
    ResidualConstraint, SupplyStatus, Translation, TypeExpr,
};
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};

use crate::infer::semantic_argument_name;

const MAX_CLAUSES_PER_FUNCTION: usize = 64;
const MAX_ANNOTATION_BYTES: usize = 4096;

struct NamedFunction {
    name: String,
    span: Span,
    params: Vec<(String, bool)>,
}

enum Clause<'a> {
    /// `#| formal class [rest]`. An unsupported class spelling has no
    /// `class`; the residual keeps it together with any trailing expression.
    Claim {
        span: Span,
        argument: &'a str,
        class: Option<&'a str>,
        residual: Option<ResidualConstraint>,
    },
    Invalid {
        span: Span,
        reason: String,
    },
}

impl Clause<'_> {
    fn span(&self) -> Span {
        match self {
            Self::Claim { span, .. } | Self::Invalid { span, .. } => *span,
        }
    }
}

/// Read explicitly adopted comments from a parsed source file. Invalid R
/// input is never evidence for a declaration: its recovered AST may invent a
/// function boundary, so the ordinary parser diagnostic owns that file.
pub fn read_records(file: &SourceFile, scope: &ScopedPaths) -> Vec<DeclarationRecord> {
    read_records_at(file, Path::new(&file.path), scope)
}

/// Match adoption against the native input path before the parser's
/// displayable path can lose filename bytes. The record itself retains the
/// parser path because checker and export source coordinates use that text.
pub fn read_records_at(
    file: &SourceFile,
    native_path: &Path,
    scope: &ScopedPaths,
) -> Vec<DeclarationRecord> {
    if !scope.matches(native_path) || crate::box_imports::rejected_by_r(file) {
        return Vec::new();
    }

    let mut named = BTreeMap::new();
    let _ = walk_stmts(&file.stmts, Walk::ALL, |node, _| {
        if let AstNode::Stmt(Stmt::Assign {
            target: Expr::Ident { name, .. },
            value: Expr::Function { params, span, .. },
            ..
        }) = node
        {
            named.insert(
                (span.start, span.end),
                NamedFunction {
                    name: name.clone(),
                    span: *span,
                    params: params
                        .iter()
                        .map(|param| {
                            (
                                semantic_argument_name(&param.name).to_owned(),
                                param.default.is_some(),
                            )
                        })
                        .collect(),
                },
            );
        }
        ControlFlow::<(), Descend>::Continue(Descend::Into)
    });

    let line_starts = crate::diagnostics::line_starts(&file.source);
    let mut grouped: BTreeMap<(usize, usize), Vec<Clause<'_>>> = BTreeMap::new();
    let mut comments = file
        .comments
        .iter()
        .filter_map(|comment| {
            line_starts
                .get(comment.line)
                .and_then(|line| line.checked_add(comment.col))
                .map(|start| (start, comment))
        })
        .collect::<Vec<_>>();
    comments.sort_by_key(|(start, _)| *start);
    let mut next_function = 0;
    let mut containing: Vec<&FunctionBody> = Vec::new();
    for (start, comment) in comments {
        while let Some(entry) = file.function_bodies.get(next_function) {
            if entry.function.start > start {
                break;
            }
            while containing
                .last()
                .is_some_and(|active| active.function.end <= entry.function.start)
            {
                containing.pop();
            }
            containing.push(entry);
            next_function += 1;
        }
        while containing
            .last()
            .is_some_and(|active| active.function.end <= start)
        {
            containing.pop();
        }
        let full_end = start.saturating_add(1 + comment.body.len());
        let mut end = full_end.min(start.saturating_add(MAX_ANNOTATION_BYTES));
        while end > start && !file.source.is_char_boundary(end) {
            end -= 1;
        }
        let Some(raw) = file.source.get(start..end) else {
            continue;
        };
        // The audited provider requires '#' and '|' to be adjacent. A
        // regular '# | ...' comment is not a typehint declaration.
        let Some(after_pipe) = comment.body.strip_prefix('|') else {
            continue;
        };
        // `typehint` reads printed source lines after trimming indentation.
        // A trailing `NULL #| ...` or `{ #| ...` comment is ordinary R prose.
        if !file.source[start - comment.col..start]
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\t'))
        {
            continue;
        }
        // Quarto cell options use `#| key: value`, not typehint's
        // whitespace-separated `#| formal class` grammar.
        if after_pipe
            .split_whitespace()
            .next()
            .is_some_and(|word| word.ends_with(':'))
        {
            continue;
        }
        let span = Span::new(start, end, comment.line, comment.col);
        let Some(innermost) = containing.last() else {
            continue;
        };
        let Some(body) = innermost.body else {
            continue;
        };
        if body.start >= start || end >= body.end {
            continue;
        }
        let key = (innermost.function.start, innermost.function.end);
        if !named.contains_key(&key) {
            continue;
        }
        let clauses = grouped.entry(key).or_default();
        // The extra entry records overflow without retaining an unbounded
        // number of annotations.
        if clauses.len() <= MAX_CLAUSES_PER_FUNCTION {
            let clause = if full_end > end {
                Clause::Invalid {
                    span,
                    reason: format!(
                        "typehint clause exceeds {MAX_ANNOTATION_BYTES} byte reader budget"
                    ),
                }
            } else {
                parse_clause(raw, span)
            };
            clauses.push(clause);
        }
    }

    grouped
        .into_iter()
        .flat_map(|(key, clauses)| {
            let Some(target) = named.get(&key) else {
                return Vec::new();
            };
            let mut claims = BTreeMap::new();
            let conflicting = clauses.iter().any(|clause| {
                let Clause::Claim {
                    argument,
                    class,
                    residual,
                    ..
                } = clause
                else {
                    return false;
                };
                let claim = (*class, residual.as_ref().map(|residual| &residual.raw));
                claims
                    .insert(*argument, claim)
                    .is_some_and(|old| old != claim)
            });
            let (source_span, budget_error) = group_extent(&clauses);
            if conflicting && budget_error.is_none() {
                // Each comment is a claim in its own span. The shared
                // resolver reports distinct exact signatures as a conflict
                // instead of choosing one.
                clauses
                    .into_iter()
                    .map(|clause| build_record(file, target, clause.span(), None, vec![clause]))
                    .collect()
            } else {
                vec![build_record(
                    file,
                    target,
                    source_span,
                    budget_error,
                    clauses,
                )]
            }
        })
        .collect()
}

fn next_token(raw: &str, after: usize) -> Option<(usize, usize)> {
    let start = raw[after..]
        .char_indices()
        .find(|(_, character)| !character.is_whitespace())
        .map(|(offset, _)| after + offset)?;
    let end = raw[start..]
        .char_indices()
        .find(|(_, character)| character.is_whitespace())
        .map_or(raw.len(), |(offset, _)| start + offset);
    Some((start, end))
}

fn parse_clause(raw: &str, span: Span) -> Clause<'_> {
    let argument_range = next_token(raw, 2);
    let class_range = argument_range.and_then(|(_, end)| next_token(raw, end));
    let (Some((argument_start, argument_end)), Some((class_start, class_end))) =
        (argument_range, class_range)
    else {
        return invalid_clause(span);
    };
    let argument = &raw[argument_start..argument_end];
    if !valid_formal(argument) {
        return invalid_clause(span);
    }
    let residual = |offset: usize, reason: &str| {
        let rest = raw[offset..].trim_end();
        let start = span.start + offset;
        ResidualConstraint {
            raw: rest.into(),
            span: Span::new(start, start + rest.len(), span.line, span.col + offset),
            reason: reason.into(),
        }
    };
    let class = &raw[class_start..class_end];
    if !valid_class(class) {
        return Clause::Claim {
            span,
            argument,
            class: None,
            residual: Some(residual(
                class_start,
                "class spelling is outside the audited simple typehint subset",
            )),
        };
    }
    // Keep the unsupported expression and its span. typehint evaluates
    // dim/not expressions at runtime. ry neither evaluates nor drops them.
    Clause::Claim {
        span,
        argument,
        class: Some(class),
        residual: next_token(raw, class_end).map(|(rest_start, _)| {
            residual(
                rest_start,
                "typehint dimension, exclusion, or value expression requires runtime evaluation",
            )
        }),
    }
}

fn invalid_clause(span: Span) -> Clause<'static> {
    Clause::Invalid {
        span,
        reason: "expected `#| formal class`".into(),
    }
}

/// The group's source range and any reader budget it exceeds. An oversized
/// range is reported at its first clause rather than copying it whole.
fn group_extent(clauses: &[Clause<'_>]) -> (Span, Option<String>) {
    let first = clauses.first().expect("group is nonempty").span();
    let last = clauses.last().expect("group is nonempty").span();
    if last.end.saturating_sub(first.start) > MAX_ANNOTATION_BYTES {
        return (
            first,
            Some(format!(
                "typehint annotation range exceeds {MAX_ANNOTATION_BYTES} byte reader budget"
            )),
        );
    }
    let span = Span::new(first.start, last.end, first.line, first.col);
    let error = (clauses.len() > MAX_CLAUSES_PER_FUNCTION)
        .then(|| format!("more than {MAX_CLAUSES_PER_FUNCTION} typehint clauses for one function"));
    (span, error)
}

fn simple_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_'))
}

fn valid_formal(word: &str) -> bool {
    word != "..." && simple_word(word)
}

fn valid_class(word: &str) -> bool {
    word.len() <= 256 && simple_word(word)
}

fn build_record(
    file: &SourceFile,
    target: &NamedFunction,
    source_span: Span,
    mut invalid: Option<String>,
    clauses: Vec<Clause<'_>>,
) -> DeclarationRecord {
    let mut parameters = Vec::new();
    let mut residuals = Vec::new();
    let mut ambiguous = None;
    for clause in clauses {
        let (argument, class, residual) = match clause {
            Clause::Invalid { reason, .. } => {
                invalid.get_or_insert(reason);
                continue;
            }
            Clause::Claim {
                argument,
                class,
                residual,
                ..
            } => (argument, class, residual),
        };
        let Some((_, defaulted)) = target.params.iter().find(|formal| formal.0 == argument) else {
            if target.params.iter().any(|formal| formal.0.contains('\\')) {
                ambiguous.get_or_insert(
                    "an encoded or escaped R formal cannot be matched by the static typehint reader"
                        .to_owned(),
                );
            } else {
                invalid.get_or_insert(format!("`{argument}` is not a formal of `{}`", target.name));
            }
            continue;
        };
        residuals.extend(residual);
        let Some(class) = class else {
            continue;
        };
        if parameters
            .iter()
            .any(|parameter: &DeclaredParameter| parameter.name == argument)
        {
            // Repeated identical clauses do not add a new claim.
            continue;
        }
        parameters.push(DeclaredParameter {
            name: argument.into(),
            form: ParameterForm::Ordinary,
            supplied: if *defaulted {
                SupplyStatus::DefaultedSuppliedOnly
            } else {
                SupplyStatus::Required
            },
            evaluation: EvaluationSemantics::Promise,
            constraint: Some(TypeExpr::ExactClass(class.into())),
        });
    }
    parameters.sort_by_key(|parameter| {
        target
            .params
            .iter()
            .position(|formal| formal.0 == parameter.name)
            .unwrap_or(usize::MAX)
    });
    let signature = DeclaredSignature {
        parameters,
        return_constraint: None,
        assignment: AssignmentSemantics::EntryOnly,
    };
    let translation = if let Some(reason) = invalid {
        Translation::InvalidSyntax(reason)
    } else if let Some(reason) = ambiguous {
        Translation::AmbiguousAttachment(reason)
    } else if let Err(error) = signature.canonical() {
        Translation::InvalidSyntax(error.to_string())
    } else if residuals.is_empty() {
        Translation::Exact(signature)
    } else if signature.parameters.is_empty() {
        Translation::Unsupported { residuals }
    } else {
        Translation::Partial {
            supported: signature,
            residuals,
        }
    };
    DeclarationRecord {
        source: DeclarationSource {
            provider: "typehint".into(),
            provider_version: Some(ry_config::config::AUDITED_TYPEHINT_VERSION.into()),
            path: file.path.clone(),
            span: source_span,
            raw: file.source[source_span.start..source_span.end].into(),
            target: DeclarationTarget {
                path: file.path.clone(),
                definition: target.span,
                display_name: Some(target.name.clone()),
            },
        },
        translation,
        evidence: EvidenceUse::AdoptedContract,
        assumptions: vec![
            "The authored comment is adopted as a static contract; execution of check_types() is not inferred".into(),
            "Simple class clauses compare R's effective class(), not storage typeof()".into(),
        ],
    }
}
