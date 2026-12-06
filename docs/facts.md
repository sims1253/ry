# Structured analysis facts

[Getting started](../README.md) · [Usage](usage.md) · [Configuration](configuration.md)

`ry dump-facts` exports versioned JSON for tools that need structured types and
analysis context. It uses the same configuration, file discovery, package
resolution, and scope capture as `ry dump-types`. It does not run the analyzed
R code or load its packages through R.

Editor hints abbreviate wide types and mark hidden fields as known; their
tooltip expands the represented facts within a visible output limit. Neither
view is a declaration language. When a tooltip says it was truncated, use
this structured export. Complete output here means that all *represented*
type fields are present, not that static analysis knows every runtime fact.

The [authored declaration model](declarations.md) is separate. Opted-in
`typehint` source comments can be exported as populated annotation records:

```sh
ry dump-facts R/ --annotations > facts-with-annotations.json
```

`--annotations` selects schema 3. Each file gains an `annotations` array of
records with source, target, translation, assumptions, and evidence use. Exact,
partial, unsupported, invalid, and ambiguous records retain those statuses;
an exported record does not assert that a runtime guard succeeded. The
existing binding `declaration` field still identifies a source definition.
If a native filename collision prevents attachment, annotation export fails
with RY117 and writes no JSON, even when only the UTF-8 filename was selected.
Exporting a directory that includes a non-UTF-8 path also fails. Remove the
collision or disable annotation export to obtain the older fact schemas.
Without `--annotations`, output keeps the schema 1 layout; `--references`
or `--opacity` selects schema 2.

Within a schema version, enumerated string values are open. A ry release can
add a new value to a field such as a type's `mode` or `length` `kind`, a
reference `reason`, or a blocker `kind`, and can add object fields. Consumers
should read an unrecognized value as missing evidence, not reject the output.
Removing a field or value, or changing what an existing value means, raises
the schema version.

```sh
ry dump-facts R/ --format json > facts.json
```

Use `--project-root DIR` to set the analysis root for files outside an R package.
Each package still uses its nearest enclosing `DESCRIPTION` directory. The
first input anchors `ry.toml` discovery, as it does for `dump-types`.

## Scope snapshots

Every exported scope and binding has `snapshot_kind: "scope_exit"`. Types
describe the states in which the recorded scope can be left. For a function,
that is the end of its body joined with the state at each `return()` the
checker models; a `return()` inside a nested function or callback, or in
a block another frame evaluates (`local()`, `with()`), leaves that
evaluation instead. There is no `--position` option. Schema 1 has no
type-at-reference or resolved-symbol contract. Add `--references` for the
bounded reference facts in schema 2.

For example:

```r
x <- 1L
y <- x
x <- "later"
```

The top-level snapshot describes `x` as character and `y` as integer. The
`declaration` for `x` points to its first assignment, `x <- 1L`. This span does
not establish which assignment produced its final value, or what type `x`
had when R evaluated `y <- x`.

Paths that skip later assignments widen the exit type:

```r
f <- function(c, n) {
  x <- 1L
  if (c) return(x)
  for (i in seq_len(n)) x <- "a"
  x
}
```

`f(TRUE, 2)` leaves through `return()` and `f(FALSE, 0)` runs the loop zero
times, so `x` exports as a union of integer and character. Unless the checker
proves that a loop runs, as for `for (i in 1:3)`, its entry state is one of
its exits. Over an empty sequence R binds a `for` variable to `NULL`, so
ry makes no claim about `i` here.

The checker analyzes nested functions using a copy of the enclosing analysis
scope. That scope can include project facts collected before the body is walked.
Anonymous function arguments are usually analyzed without recording their
scopes. Named functions inside those arguments can still have records. A
missing record means that ry did not export that fact; it does not prove that
a scope or binding does not exist.

## What facts do not prove

A concrete fact is what static analysis derives from the source under the
assumptions below. It is not an observation of a run. Before a consumer acts
on a fact as if it held at runtime, such as skipping a type check, it needs
its own guard for each assumption.

- **No method dispatch.** A base function's result comes from its stub, as
  if no S3 method runs. With a method defined for the argument's class, R
  returns whatever the method returns:

  ```r
  g <- function(v) {
    n <- length(v)  # exported as integer[1]
    n
  }
  length.foo <- function(x) "not a length"
  typeof(g(structure(list(), class = "foo")))  # "character"
  ```

  Making every such result opaque would cost most diagnostics, so this is a
  documented assumption rather than a bug.

- **Frame writes the source does not show.** A callee can write to its
  caller's frame, so a value fact holds only between operations that could
  change the frame:

  ```r
  h <- function() assign("x", "a", envir = parent.frame())
  f <- function() {
    x <- 1L  # f's x is exported as integer[1]
    h()
    x
  }
  typeof(f())  # "character"
  ```

- **Class.** A known empty class list means that ry saw no class attribute
  from stub contracts and local construction. It is not proof of
  `!is.object(x)`. A stub can omit a class: `table(c(1, 1, 2))` is exported
  with a known empty class, but `oldClass()` returns `"table"` in R. S4
  slot definitions and superclass chains are not exported (proven `new()` and
  `setClass()` generator instances export only their direct class name), and
  implicit classes are never exported: a matrix
  has `class(m)` `c("matrix", "array")` and a closure has `"function"`, with
  `oldClass()` `NULL` for both.

- **`binding.type` is not a scope invariant.** It is the type at scope exit
  (see [Scope snapshots](#scope-snapshots)). Earlier statements in the scope
  can see a different type for the same name.

## Opacity statistics

```sh
ry dump-facts R/ --opacity > facts.json
```

`--opacity` selects schema 2 or later and adds
`capabilities.opacity_statistics: "call_results"` and an `opacity` object to
each file. The object counts the function calls that the diagnostic walk
inferred in the file (`calls`) and how many of those results are opaque
(`opaque`). `reasons` maps each attributed reason to its count: `no-stub`,
`import-without-stub`, `s3-unknown-class`, or `s4-uncertain`. Opaque results
with no recorded reason count as `unattributed`, for example a project
function whose own return is opaque. `unstubbed_callees` maps
`pkg::name` (or a bare name when the package is unknown) to its number of
call sites. `functions` repeats the counts for each function body, with its
`name` (null when anonymous) and `span`, and counts only the calls that are
directly in that body. `call_sites` lists every observed call in source
order with its `span`, whether it is `opaque`, its `reason` and `callee` (both
null unless attributed), and `function`, the index into `functions` of the
innermost body that contains it (null at top level). A file with parse or
encoding errors records no calls, since parser repair may have invented
them. The reason set is open: a later release can attribute
more reasons, so some results now counted as `unattributed` may move to a
named reason.

## Reference facts (schema version 2)

```sh
ry dump-facts R/ --references > facts.json
```

`--references` or `--opacity` selects schema 2. Without either flag (or
`--annotations`), `dump-facts` emits schema 1.
`dump-types` keeps its own output format. Reference capture runs alongside
scope capture in the same project check, without changing diagnostic inference.

Schema 2 keeps the scope and binding snapshots below. At the root it replaces
`snapshot_kind` with `scope_snapshot_kind: "scope_exit"` and adds:

```json
"capabilities": {
  "scope_snapshots": true,
  "reference_facts": "same_file_ordered_prefix",
  "reference_coverage": "partial"
}
```

Each file also has `definitions` and `references`. A definition contains `id`,
`name`, `kind` (`"assignment"` or `"formal"`), `span`, and `scope_span`.
The span identifies the source definition; the scope span identifies its
lexical scope. Reference and definition names retain the checker's raw
spelling, including backticks; these are not canonical R symbol names.
Use the reference-to-definition ID for identity, not a join by name.
IDs are local to this file and analysis snapshot. Join them
only within the same file, source hash, and context ID. Unchanged inputs
produce deterministic output. IDs carry no identity outside that snapshot;
do not reuse them after its source hash or context ID changes.

Each reference contains:

| Field | Meaning |
| --- | --- |
| `name`, `span` | The read name and its source token. |
| `snapshot_kind` | `"reference"`; evidence at this read, not scope exit. |
| `resolution_status` | `"resolved"`, `"ambiguous"`, `"unresolved"`, or `"unsupported"`. |
| `definition_id` | An ID in this file's `definitions`, or `null`. |
| `type_at_reference` | A structured type, or `null` when resolution is not established. |
| `reason` | The checker's explanation for missing evidence, or `null`. |
| `blocker` | One primary restriction with `kind`, `cause`, `span`, and `scope_span`, or `null`. See [blocker provenance](#blocker-provenance). |

The checker supports a conservative subset of same-file code: literal
assignments, copies of established bindings, and a function's own formals and
locals. Ordinary literal/copy reassignments to non-formal locals get a distinct
definition ID for each write. A read uses the definition installed at that
point, after the preceding assignment's RHS has been analyzed. A copy gets its
own definition ID and keeps the source binding's established type.

A formal has unknown type even when it has a default. R callers can supply a different value. Reading a formal can force
caller or default code that changes the frame. After that read, the checker
discards binding identities for the rest of the scope, including nested
functions analyzed from it. A fresh assignment cannot restore that evidence.
The formal read itself may resolve with unknown type, but a copy made from
that read and later reads remain unsupported. Reads without an established
own-scope assignment value, including outer, external, and unresolved names,
apply the same barrier.

For example, in `x <- 1L; y <- x; y`, the read of `x` resolves to its assignment
with integer type. The read of `y` resolves to the copy assignment with the
same type.

The supported subset assumes ordinary initial bindings. It does not certify
behavior under arbitrary ambient active bindings. Consistently spelled
backtick names without escapes are supported. Unquoted namespace-qualified
names, dots arguments, escaped names, syntax-primitive names, and reassignment
through equivalent plain/backtick spellings are excluded. A differently
spelled read cannot resolve by matching a decoded name.

Calls, operators, indexing, control flow, nonstandard evaluation, and other
unsupported statements end the supported prefix. Except for the bounded read
below, the entire statement and its suffix remain unsupported, including fresh
literal assignments. Earlier
proven reads retain their definition IDs and types. This does not establish
evaluation order inside an unsupported expression. Top-level braces that the
parser flattens into a statement sequence follow that sequence.

A standalone `base::length(x)` statement can capture its one unnamed ordinary
identifier argument when callable provenance and the shared `sole_argument`
forcing contract are proven. An established local keeps its assignment ID and
type; an own formal keeps its formal ID with unknown type. The namespace callee
has no same-file definition. Aliases, bare/custom callees, named or multiple
arguments, parenthesized/nested expressions, and assignment RHS calls are
excluded. Shadowing `::`, earlier barriers, and uncertain bindings also prevent
proof. Comments between the direct call's tokens do not change its shape.

The call still ends the prefix, even for a known local, because dispatch can
change bindings. In `f <- function(p = { x <- "changed"; 1L }) { x <- 1L;
base::length(p); x }`, `p` may resolve with unknown type; the final `x` remains
unsupported.

Mixed equivalent spellings, writes to formals, and unsupported declaration
names still exclude the whole lexical scope. Nested function bodies remain
unsupported if their enclosing scope contains an opaque statement, even after
the function's definition: those bodies can run later. Default expressions and
reads captured from enclosing scopes are unsupported. Unresolved, ambiguous,
and unsupported records have no definition ID or type. A missing record is also
unavailable evidence: the export does not promise to enumerate every possible
runtime read. Check the status of each record. A concrete scope-exit type
cannot fill a gap in reference evidence, and a resolved reference alone does
not establish that a rename or other edit is safe.

See the [fixed coverage panel](corpus/reference-prefixes.md) for measured
changes and unchanged real-source cases.

### Blocker provenance

`blocker` explains a refusal; it never supplies a definition, type, or runtime
read order. Its spans use the same original-source byte and line/column format
as reference spans. `scope_span` identifies the scope that owns the blocker,
which can be an ancestor of the reference's scope. `span` is `null` when the
operation is not located. A null blocker means no additional provenance was
recorded, not that the reference is safe.

Only **one primary blocker** is reported. It is not an exhaustive list. Static
inventory uses this deterministic precedence:

1. An inherited restriction retains the ancestor's original cause and spans.
   Parse errors restrict the whole file; the earliest error span is reported.
2. Whole-scope declaration restrictions take precedence over all statement
   barriers, even for reads before the declaration. The first restriction in
   formal order, then assignment traversal order, wins. A write that is both
   a formal write and a spelling conflict is reported as `formal_write`.
3. The first unsupported statement blocks itself and its suffix. It is
   `containing_statement` for reads in that statement, then `prior_statement`
   for later reads, even if their own statement is also unsupported.
4. Lazy default expressions are inventoried separately with `lazy_default`;
   their nested functions inherit that restriction.

| `kind` | `cause` codes | Location |
| --- | --- | --- |
| `containing_statement`, `prior_statement` | `unsupported_statement` | First unsupported statement and its owning scope; expression spans may omit wrapping parentheses. |
| `inherited_scope` | Original ancestor cause from this table. | Original ancestor blocker and owner, not the nested read. |
| `whole_scope` | `parse_error`, `duplicate_formal`, `unsupported_formal`, `unbacked_formal`, `formal_write`, `mixed_spelling`, `unsupported_declaration` | Error region, formal, or assignment target; owning scope. |
| `default_expression` | `lazy_default` | Default expression and function scope. |
| `prior_read` | `unsafe_read` | First unsafe read observed by the semantic walk and its owning scope. |
| `semantic_effect` | `unknown_effect` | Unknown operation span; owning scope is retained. |

`parse_error` is available to library consumers that capture a recovered syntax
tree. `ry dump-facts` rejects files with parse errors before capture and does
not export this cause.

For `after_unsafe_read`, the blocker is the first unsafe read, or
`unknown_effect` if an unlocated invalidation came first. A later unsafe read
cannot replace it. Conflicting observations discard blocker provenance along
with definition and type evidence. A resolved read has no blocker.

`reason` is one of `unsupported_scope`, `not_observed`, `after_unsafe_read`,
`unknown_environment`, `deferred_capture`, `untracked_binding`,
`unbound_name`, `untracked_lookup`, or `conflicting_observations`. A reason
with no recorded provenance has `blocker: null`.

See the [blocker regression panel](corpus/reference-blockers.md) for preserved
legacy facts and the primary-reason breakdown on selected real sources.

## Schema version 1

The top-level JSON object contains:

| Field | Meaning |
| --- | --- |
| `schema_version` | Integer `1`. Consumers must check this before reading facts. |
| `producer` | ry `version` and `executable_hash`. |
| `snapshot_kind` | `"scope_exit"`. |
| `coordinates` | Encoding and position conventions below. |
| `configuration` | Effective config, its root, and environment profile roots. |
| `contexts` | Per-project analysis identities and their inputs. |
| `discovery` | Whether size/depth limits omitted input, with truncation details. |
| `files` | Analyzed files, their source hashes, context IDs, and scopes. |

Consumers must treat absent fields as unavailable evidence. `null` represents
an unavailable optional value, such as an unrecorded declaration span.
An empty array is a known empty collection only when its enclosing object's
`kind` establishes that knowledge.

### Files and scopes

A file has `path` (an absolute canonical path), `source_hash`, `context_id`,
`scopes`, and `imports`. `imports` maps names to package names from static
workspace resolution. These names need not appear in captured lexical bindings;
the mapping does not establish resolution at a reference. The source hash covers the exact UTF-8 file bytes, including
line endings. ry rejects a non-UTF-8 file instead of returning byte offsets
into transcoded text. After removing identical input paths, it rejects distinct paths that resolve
to the same canonical file.

A scope has `kind` (`"top"` or `"function"`), `name` (string or `null`),
`snapshot_kind`, `span`, `data_mask_unknown`, `search_path_unknown`, and
`bindings`. The uncertainty flags come directly from the checker. They can
be true even when some bindings have concrete types. They do not enumerate
all sources of uncertainty in R.

A binding has:

| Field | Meaning |
| --- | --- |
| `name` | The binding's name in this scope snapshot. |
| `kind` | `"param"`, `"local"`, or `"unclassified"`. |
| `snapshot_kind` | `"scope_exit"`. |
| `type` | The structured type below. |
| `declaration` | A source site and its role, when available. |
| `origin` | Raw checker alias and derivation metadata. |

`param` identifies an own formal that still has the checker's parameter marker.
`local` identifies a name with a syntactic assignment site in this scope's AST.
These categories describe recorded metadata, not proof that an assignment
executes or supplies the final value. An AST walker can see assignments in
quoted or defused code.

Other bindings are `unclassified`. The scope model does not record enough
provenance to distinguish captured names, runtime bindings, and names inserted
by dynamic operations such as `assign()`. A name without an own syntactic site
therefore has no declaration span, even if an enclosing scope or package import
has the same name. Static package imports remain available in the file's
`imports` map.

`declaration.kind` is `"formal"`, `"first_assignment"`, or `"unavailable"`.
`declaration.span` is a span or `null`. `first_assignment` means the first
syntactic assignment in this scope, not the first executed assignment.
Synthetic, missing, empty, or invalid declaration spans become `null`.
`declaration.defines_final_value` is always `"not_established"`.

`origin` contains:

- `callee_alias`: raw checker metadata with `target` (a name) and
  `resolution: "not_established"`, or `null`.
- `list_derived`: whether the checker marks the binding as list-derived.
- `default_parameter_derived`: whether its type came from a parameter default.

These fields are snapshot metadata. Callee-alias metadata can remain on a
binding with a non-function type, such as an integer copied from a name that
shadows a package function. It does not establish that a value is callable,
that the name resolves to a particular definition, or that a rename is safe.

### Types

Each type is an object with `kind: "r_type"` and the following fields:

| Field | Shape |
| --- | --- |
| `mode` | `logical`, `integer`, `double`, `complex`, `character`, `raw`, `list`, `null`, `function`, `environment`, `language`, `opaque`, or `union`. |
| `length` | `{"kind":"known","value":N}`, `{"kind":"unknown"}`, `{"kind":"nonempty"}` (exact count unknown, provably at least one), or `{"kind":"at_least","value":N}` (exact count unknown, provably at least `N`, with `N >= 2`). |
| `class` | `kind` (`known` or `unknown`), ordered `names`, `capacity: 4`, and `may_be_truncated`. |
| `columns` | `{"kind":"unknown"}` or an object with `kind` (`complete` or `partial`), `entries`, and `locally_constructed`. |
| `members` | `{"kind":"not_applicable"}`, `{"kind":"unknown"}`, or `{"kind":"known","types":[...]}`. |
| `function` | `{"kind":"not_applicable"}`, `{"kind":"unknown"}`, or the partial signature below. |

`opaque` means the storage mode is unknown; other fields may still carry
information. `environment` is a known environment; its class is never
established, because environment attributes are shared by reference.
`language` is a known symbol or call (`is.language()`), including formulas.
Both export `function` as `not_applicable`. A known empty class list means no explicit class was found;
see [What facts do not prove](#what-facts-do-not-prove). The checker
stores at most four class names. At capacity, `may_be_truncated` is true
because it cannot establish whether the original vector was longer.

Column entries have `key` and a recursive `type`. Order and duplicate keys
are preserved. A key is the checker's schema key, not necessarily a literal
field name. For unnamed list elements, the checker uses synthetic keys such
as `[[1]]`. A literal field named `[[1]]` can have the same key; the type model
does not retain enough provenance to distinguish these cases. Do not use a
schema key alone as evidence for a named-field edit. `complete` with `entries: []` is a known empty schema;
`partial` with `entries: []` establishes no columns but allows others;
`unknown` has no schema evidence. `locally_constructed` is the checker's
construction marker, not a guarantee that later operations cannot change it.

Union `members.types` contains recursively structured alternatives. A function
with a recorded signature has:

```json
{
  "kind": "partial",
  "params": [],
  "parameters_complete": false,
  "return_type": {
    "kind": "r_type",
    "mode": "integer",
    "length": {"kind": "known", "value": 1},
    "class": {"kind": "known", "names": [], "capacity": 4, "may_be_truncated": false},
    "columns": {"kind": "unknown"},
    "members": {"kind": "not_applicable"},
    "function": {"kind": "not_applicable"}
  }
}
```

`params` holds ordered parameter types where available. It does not encode a
complete named-formal contract, defaults, or R argument matching. An empty
`params` array does not establish that a function accepts no arguments.
The export has no NA facts because the checker does not model them.

### Source spans

A source-backed span has this shape:

```json
{"bytes": [0, 2], "start": [1, 1], "end": [1, 2]}
```

`bytes` is a zero-based, half-open UTF-8 byte range. Slice the original source
as `source[start_byte:end_byte]` after checking its hash. Declaration spans
cover the raw source token: a backtick-quoted name includes its backticks,
while `name` retains the checker's spelling. `start` and `end`
are one-based `[line, column]` pairs. Columns count Unicode scalar values;
a tab counts as one character, not a display-width expansion. Lines advance
at LF, so CRLF bytes remain part of the source and byte ranges.

Function scope spans cover the function literal when the original AST has
that site. The top-level span covers the file. A scope synthesized during
analysis can have `span: null`. A span alone establishes no resolved symbol
identity; schema 2 uses explicit reference-to-definition IDs for that evidence.

### Cache identities and ordering

All hashes use SHA-256 and have a `sha256:` prefix. `producer.executable_hash`
covers the running binary, so rebuilding ry can invalidate facts without a
version change. It also identifies the embedded typeshed contents.

Each context has an `id` and an `inputs` object. The ID hashes the compact JSON
encoding of `inputs`, with sorted object keys. Inputs include:

- the canonical resolution root and producer identity;
- the hash of effective configuration, including environment profile roots;
- bundled typeshed source metadata, its build identity, and a hash of all
  successfully loaded custom stub content after overrides;
- canonical paths and source hashes for every analyzed file in the group;
- a hash of the resolved workspace maps and sets supplied to the checker,
  including imports, attached packages, per-file package search order (whole
  `import()`s including `except` exclusions, pre-attached packages, and
  base-first flags), serialized bindings, S3 methods, and
  embedded stubs degraded for version drift with their installed and audited
  releases;
- effective built-in environment bindings for every analyzed file, including
  Shiny classification triggered by unselected `app.R`, `server.R`, or `ui.R`;
- degraded-scope reports from workspace resolution.

Use the file path, source hash, and context ID together. A change to another
file, a custom stub, or static package metadata can change a file's facts
without changing its own source hash. Paths are local identities, not IDs
that remain stable when a project moves. These hashes describe the resolved
inputs for this run; they are not a filesystem watcher or a promise that R's
runtime environment matches the static model.

References and definitions sort by byte start and end. Definition IDs retain
the checker's allocation order, so IDs need not increase through the array.
Files sort by canonical path; contexts by ID; scopes by byte start, byte end,
then kind; bindings by name. JSON object keys sort lexically. Union alternatives
sort by their compact structured JSON. Class names, columns, and parameter
types retain their meaningful order. No timestamps appear in the output.

## Failures and incomplete discovery

Diagnostics do not fail the export. Invalid options, missing/unreadable files,
parse failures, non-UTF-8 input or paths, and invalid configuration return a nonzero
status without emitting facts. Malformed custom stubs follow the shared
loader's policy: warn on stderr and use the valid stubs. Context identity
covers the stubs actually used.

Size and depth limits set `discovery.complete` to false and list the omitted
files or directories. Config exclusions and normal package discovery rules
still apply. Hitting `index.max-files` fails the export because filesystem
traversal order cannot establish a deterministic subset. Narrow the input or
raise the limit. Check discovery completeness before treating an export as a
census of the requested project.

## Observed profiles

An observed profile records what a real run saw at scope exit, so a tool can
check facts against it. ry never runs R and does not produce profiles. A
runtime tracer (robigo, or a GNU R tracer) writes them. The
`ry-observation-compare` dev tool in `crates/ry-testkit` reads a `dump-facts`
export (schema 1, 2, or 3) and a profile, and reports where they disagree.
It is a development check, not part of the `ry` CLI.

```sh
ry dump-facts . > facts.json
cargo run -p ry-testkit --bin ry-observation-compare -- \
  --facts facts.json --observed profile.json --root . --report report.json
```

### Profile schema version 1

```json
{
  "schema_version": 1,
  "producer": {"name": "robigo", "version": "0.3.0"},
  "runtime_version": "R 4.6.2",
  "files": [{
    "path": "R/a.R",
    "source_hash": "sha256:…",
    "scopes": [{
      "kind": "function",
      "span": {"bytes": [15, 40]},
      "calls": 2,
      "bindings": [{"name": "x", "observed": [
        {"exit": "normal", "mode": "integer", "length": 1, "class": [],
         "attributes": [], "has_na": false,
         "active_binding": false, "unforced_promise": false}
      ]}]
    }]
  }]
}
```

| Field | Meaning |
| --- | --- |
| `producer`, `runtime_version` | Who observed, and under which runtime. |
| `files[].path` | Relative to the comparison root, or absolute. Use `/` separators. An absolute path outside the root joins only the same absolute path. |
| `files[].source_hash` | `sha256:` of the exact file bytes, as in facts. |
| `scopes[].kind` | `"top"` or `"function"`. |
| `scopes[].span.bytes` | Zero-based UTF-8 byte range of the `function` literal (the top scope starts at 0). Byte offsets, not character columns. |
| `scopes[].calls` | How many times the scope was entered. |
| `bindings[].name` | The R symbol name, without backticks. Scope keys and binding names are unique; the tool rejects repeats. |
| `bindings[].observed[]` | One entry per scope exit that had the binding. |
| `exit` | `"normal"` (end of body or `return()`) or `"error"` (left by a condition). |
| `mode` | ry's mode vocabulary: `typeof()` mapped to `logical`, `integer`, `double`, `complex`, `character`, `raw`, `list`, `null`, `function` (closure, builtin, special), `environment`, `language` (symbol, call), or `other` for any type ry does not model. `NULL` is spelled `null`. |
| `length` | Storage length without method dispatch, such as `length(unclass(x))`. Facts assume no S3 method runs. |
| `class` | `oldClass()`: the explicit class attribute, `[]` when absent. |
| `attributes`, `has_na` | Recorded for later schema work; not compared yet. |
| `active_binding`, `unforced_promise` | The observation went through an active binding, or had to force a promise. Both default to `false`. |

Enumerated values are open, as in facts: an unrecognized `mode`, `exit`, or
`kind` makes the comparison `incomparable`, never a conflict. A breaking
change raises `schema_version`.

### Comparison

Files join on their root-relative path, and scopes on (path, kind, start of
`span.bytes`). A changed `source_hash` makes the file's bindings
`incomparable`. Only `param` and `local` bindings are compared. Each
observation is checked against the fact's `mode`, `length`, and `class`:

- A union matches when some member matches. A union with `unknown` members,
  `opaque` mode, and `unknown` length leave the value open.
- `known` length must be equal, `nonempty` at least 1, `at_least` at least `N`.
- A known non-empty class must equal `oldClass()`, or be its prefix when
  `may_be_truncated`. A known empty class is not proof of no class (see
  [What facts do not prove](#what-facts-do-not-prove)), so an observed class
  only makes the result an opportunity.

Each binding gets one verdict:

| Verdict | Meaning |
| --- | --- |
| `agree` | Every comparable observation matches, and the fact was precise. |
| `opportunity` | Every comparable observation matches, but the fact left mode or length open, or claimed no class where the run saw one. |
| `conflict` | Some observation does not match. `conflict` says which kind (below). |
| `incomparable` | No conflict, but some observation could not be compared: unrecognized values or a stale file. |
| `unobserved` | The profile has no observation for the binding. |

A conflict is `unsound` when a normal exit of an ordinary binding
contradicts the fact. That is a ry bug. Otherwise it is `unmodelled_path`
when an unflagged error exit contradicts it, because scope-exit facts
describe normal exits. It is `artefact` when only `active_binding` or
`unforced_promise` observations contradict it. Bindings in a facts scope
of an unrecognized kind or with `span: null`, and escaped names, are `incomparable`; a profile scope of an
unrecognized kind joins nothing and is listed as unmatched. A
backtick-quoted fact name matches only the profile's bare symbol, and is
`incomparable` when the profile also has the backticked spelling. The JSON report lists every binding with its
verdict and a reason, plus profile files and scopes that matched nothing
(often a sign of a broken join). The text summary lists every conflict. The
tool exits 1 when any binding is `unsound` and 2 on invalid input.

`crates/ry-testkit/testdata/observation/` holds committed sources and a
profile that CI replays against a fresh export.
