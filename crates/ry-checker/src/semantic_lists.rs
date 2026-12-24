//! Registry of hardcoded semantic lists.
//!
//! Every hardcoded list of R names used for semantic decisions is registered
//! here. Each entry states its claim and declares the single check that
//! validates it. The registry is the single source of truth: production code
//! reads from the constants defined here, so adding a member in only one
//! representation is a drift the coherence test catches.
//!
//! Two check kinds are permitted:
//!
//! - [`CheckKind::TypeshedAgreement`] — every item must exist in the embedded
//!   typeshed (base, rlang, …): a function stub, an ambient function, or an
//!   S3-generic global. Adding an item to the list without a matching
//!   typeshed entry fails the test.
//! - [`CheckKind::ROracle`] — the list must match R's own behaviour, verified
//!   by running `Rscript --vanilla`. Adding an item R does not recognise as
//!   part of the asserted group fails the test.

/// How a registered semantic list is validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckKind {
    /// Every item exists in the embedded typeshed (base, rlang, …).
    TypeshedAgreement,
    /// The list matches R's own behaviour, verified by running Rscript.
    ROracle,
}

/// A registered hardcoded semantic list.
#[derive(Debug)]
pub struct SemanticList {
    /// Stable identifier used in test output and the coherence test.
    pub name: &'static str,
    /// The items in the list. Production code references this slice.
    pub items: &'static [&'static str],
    /// The single check that validates this list.
    pub check: CheckKind,
    /// A human-readable statement of the list's semantic claim.
    pub claim: &'static str,
}

/// Base and rlang calls that hand a function's own arguments to other code
/// without naming each formal: `match.call()`, `sys.call()`, `rlang::call_match()`,
/// and `rlang::current_call()` capture the call; zero-argument `environment()`
/// and `rlang::current_env()` return the current frame; `mget()`, `get()`, and
/// `get0()` on that frame read its bindings by string. A narrow subset of
/// [`FRAME_REFLECTION`]: calls that reach the caller's frame instead
/// (`parent.frame()`) or evaluate code (`eval()`, `local()`) are left out.
/// RY111 treats a function that calls one of these as reading every formal
/// (#974, #1014).
pub const ARGUMENT_REFLECTION: &[&str] = &[
    "match.call",
    "sys.call",
    "call_match",
    "current_call",
    "environment",
    "current_env",
    "mget",
    "get",
    "get0",
    "UseMethod",
    "NextMethod",
    "callNextMethod",
    "callGeneric",
];

/// Base, methods, and rlang calls that can reach a frame's promises without naming
/// the formal: frame and call reflection, environments whose parent is the
/// calling frame, evaluation of constructed code, by-string lookup, and
/// method dispatch that re-matches the original promises. A call to a
/// function outside the typeshed is rejected separately, so the list
/// matters most where these names occur as values or strings.
pub const FRAME_REFLECTION: &[&str] = &[
    "UseMethod",
    "NextMethod",
    "standardGeneric",
    "callNextMethod",
    "callGeneric",
    "Recall",
    "environment",
    "parent.frame",
    "sys.frame",
    "sys.frames",
    "sys.call",
    "sys.calls",
    "sys.function",
    "sys.status",
    "sys.parent",
    "sys.parents",
    "match.call",
    "match.fun",
    "as.environment",
    "pos.to.env",
    "new.env",
    "parent.env",
    "topenv",
    "list2env",
    "local",
    "with",
    "within",
    "subset",
    "transform",
    "eval",
    "evalq",
    "eval.parent",
    "source",
    "sys.source",
    "get",
    "get0",
    "mget",
    "exists",
    "dynGet",
    "ls",
    "objects",
    "eapply",
    "delayedAssign",
    "makeActiveBinding",
    "save",
    "dump",
    "as.function",
    "browser",
    "parse",
    "str2lang",
    "str2expression",
    "as.name",
    "as.symbol",
    "sym",
    "syms",
    "current_env",
    "current_call",
    "current_fn",
    "caller_env",
    "caller_fn",
    "caller_call",
    "frame_call",
    "frame_fn",
    "env",
    "child_env",
    "new_environment",
    "env_clone",
    "env_parent",
    "env_tail",
    "env_names",
    "env_get",
    "env_get_list",
    "env_has",
    "env_print",
    "fn_env",
    "as_environment",
    "with_env",
    "locally",
    "eval_bare",
    "eval_tidy",
    "parse_expr",
    "parse_exprs",
    "quo",
    "quos",
    "quo_get_env",
    "new_quosure",
    "as_quosure",
];

/// Syntax call spellings whose visible replacement invalidates literal Ops proof.
/// Backticked entries reflect the parser's retained spelling of bindings.
pub const OPS_PROOF_SYNTAX: &[&str] = &[
    "{",
    "`{`",
    "(",
    "`(`",
    "function",
    "`function`",
    "<-",
    "`<-`",
    "=",
    "`=`",
    "<<-",
    "`<<-`",
    "::",
    "`::`",
    ":::",
    "`:::`",
    "if",
    "`if`",
    "for",
    "`for`",
    "while",
    "`while`",
    "repeat",
    "`repeat`",
    ":",
    "`:`",
    "%in%",
    "`%in%`",
    "&&",
    "`&&`",
    "||",
    "`||`",
    "%>%",
    "`%>%`",
    "%T>%",
    "`%T>%`",
    "%<>%",
    "`%<>%`",
];

// ── Registered lists ──────────────────────────────────────────────────────

/// R operators that can appear as S3 generic names (e.g. `+.widget`).
///
/// Checked by R oracle: the set equals `getGroupMembers("Arith")` joined with
/// `getGroupMembers("Compare")` — the two operator groups R recognises for
/// S3 dispatch.
pub const OPERATORS: &[&str] = &[
    "+", "-", "*", "/", "^", "%%", "%/%", "==", "!=", "<", "<=", ">", ">=",
];

/// R foreign-function-interface primitives.
///
/// Re-exported from ry-core. The typeshed-agreement coherence test is
/// registered below.
pub use ry_core::FFI_PRIMITIVES;

/// Containers whose named arguments become named elements of the result, so
/// `<-` typed where `=` was meant silently drops the name.
///
/// Checked by R oracle: each function preserves argument names in its output.
pub const NAME_CARRYING_CONTAINERS: &[&str] = &["list", "c", "data.frame", "structure"];

/// `data.frame()` arguments that are metadata, not columns.
///
/// Checked by R oracle: the set equals the non-`...` parameter names of
/// `formals(data.frame)`.
pub const METADATA_ARGS: &[&str] = &[
    "row.names",
    "check.rows",
    "check.names",
    "stringsAsFactors",
    "fix.empty.names",
];

/// Functions whose ordinary calls dispatch through the S3 `Math` group
/// generic, so `abs(x)` can hit a `Math.foo` method (the `Ops` group is
/// operator syntax, handled in `infer/binop.rs`).
///
/// Checked against R's Math and Math2 inventories and the embedded base
/// typeshed. S3 uses Math for both S4 subgroups, including round and signif.
pub const S3_MATH_GENERICS: &[&str] = &[
    "abs", "acos", "acosh", "asin", "asinh", "atan", "atanh", "ceiling", "cos", "cosh", "cospi",
    "cummax", "cummin", "cumprod", "cumsum", "digamma", "exp", "expm1", "floor", "gamma", "lgamma",
    "log", "log10", "log1p", "log2", "round", "sign", "signif", "sin", "sinh", "sinpi", "sqrt",
    "tan", "tanh", "tanpi", "trigamma", "trunc",
];

/// Functions whose ordinary calls dispatch through the S3 `Summary` group
/// generic, so `sum(x)` can hit a `Summary.foo` method. This is exactly
/// R's `Summary` group.
///
/// Checked by typeshed agreement: every member exists in the embedded base
/// typeshed's `functions` map.
pub const S3_SUMMARY_GENERICS: &[&str] = &["all", "any", "max", "min", "prod", "range", "sum"];

/// The four S3 group-generic group names, i.e. the method-name prefixes
/// (`Ops.foo`, `Math.foo`, ...) whose definitions register as group
/// methods rather than needing the first-parameter heuristic.
///
/// Checked by typeshed agreement: every name is declared in the embedded
/// base typeshed's `globals.s3_generics`.
pub const GROUP_GENERICS: &[&str] = &["Ops", "Math", "Summary", "matrixOps"];

/// Whether `name` is one of the S3 group-generic group names.
pub(crate) fn is_group_generic(name: &str) -> bool {
    GROUP_GENERICS.contains(&name)
}

/// S7 constructor entry points: calls whose result is a callable S7
/// class, generic, or S3-interop class object, so the bound variable is
/// callable even though it is not a function literal.
///
/// Checked by R oracle: all three are exported by the S7 package (the
/// check skips when S7 is not installed).
pub const S7_OBJECT_CONSTRUCTORS: &[&str] =
    &["S7::new_class", "S7::new_generic", "S7::new_S3_class"];

/// Call constructors that quote their language arguments: a formula, an
/// expression vector, or a tidyselect column specification. Names inside
/// them resolve later in a model/data environment, not at construction
/// time.
///
/// Checked by R oracle: each member accepts a bare, undefined symbol
/// without evaluating it (`~` and `expression` in vanilla R; `vars` via
/// ggplot2, skipped when ggplot2 is not installed).
pub const QUOTING_FORMS: &[&str] = &["~", "expression", "vars"];

/// Whether `name` constructs a quoted language object (formula,
/// expression vector, or tidyselect column specification).
pub(crate) fn is_quoting_form(name: &str) -> bool {
    QUOTING_FORMS.contains(&name)
}

/// Elementwise `map`-family callees with a data-first, callback-second
/// shape: base `lapply`/`sapply`/`vapply` and the purrr `map` verbs.
/// RY110 reads `result <- <verb>(data, helper)` as elementwise
/// validation provenance for a guard-helper `helper`. `walk` is
/// deliberately excluded: it returns its input, so `all(walk(...))`
/// tests the data, not the verdicts.
///
/// Checked by R oracle: each member applies its function argument once
/// per element of its data argument in order and returns the per-element
/// results. Base members resolve in vanilla R; the purrr verbs resolve
/// via the purrr package, skipped when it is not installed.
pub const VACUOUS_MAP_FAMILY: &[&str] = &[
    "lapply", "sapply", "vapply", "map", "map_lgl", "map_int", "map_dbl", "map_chr", "map_vec",
];

/// Whether `name` is an elementwise `map`-family callee RY110 may read
/// validation provenance from.
pub(crate) fn is_vacuous_map_family(name: &str) -> bool {
    VACUOUS_MAP_FAMILY.contains(&name)
}

/// Bindings injected for Shiny application server fragments.
///
/// Checked by R oracle: these are the conventional parameters of a Shiny
/// server function, as documented by the `shiny` package.
pub const BUILTIN_ENVIRONMENT_BINDINGS: &[&str] = &["input", "output", "session"];

/// Singleton class replacements that can change the payload's storage type.
/// Multi-element class vectors do not take R's intrinsic coercion path.
pub const CLASS_ASSIGNMENT_COERCERS: &[&str] = &[
    "numeric",
    "integer",
    "double",
    "logical",
    "character",
    "complex",
    "raw",
    "list",
    "expression",
];

/// `class()` of a plain double, integer, character, and logical literal, in
/// that order: the class an S4 dispatch position receives from one.
pub const LITERAL_CLASSES: &[&str] = &["numeric", "integer", "character", "logical"];

/// Built-in methods classes whose default new() result has no object bit.
/// Their implicit class must not be turned into an explicit S3 dispatch class.
pub const PLAIN_NEW_CLASSES: &[&str] = &[
    "(",
    "{",
    "<-",
    "array",
    "builtin",
    "call",
    "character",
    "complex",
    "double",
    "environment",
    "expression",
    "externalptr",
    "for",
    "function",
    "if",
    "integer",
    "list",
    "logical",
    "matrix",
    "name",
    "NULL",
    "numeric",
    "raw",
    "repeat",
    "special",
    "while",
];

/// Base calls that always return an environment.
///
/// Checked by R oracle: `is.environment()` holds for each zero-argument call.
pub const ENVIRONMENT_CONSTRUCTORS: &[&str] = &["new.env", "globalenv", "emptyenv", "baseenv"];

/// Base heads whose bare spelling RY124's guard indexing trusts
/// only unmasked: the diverging `stop`, the opt-in probes, and
/// the wrapper heads (`isTRUE`, `nzchar`, `identical`) through
/// which a probe result is established. A local or file-level
/// binding of any of these names shadows the base meaning the
/// guard logic relies on.
pub const GUARD_SHADOWED_HEADS: &[&str] = &[
    "stop",
    "interactive",
    "getOption",
    "Sys.getenv",
    "isTRUE",
    "nzchar",
    "identical",
];

/// Base numeric math functions recognized by RY100 (comparison inside
/// a math call) and RY122 (deterministic operand inside a self-
/// comparison): the single-argument `Math`-group primitives plus
/// `round`, which take a numeric first argument.
pub const BASE_MATH_FNS: &[&str] = &[
    "abs", "sqrt", "exp", "log", "log2", "log10", "log1p", "floor", "ceiling", "round", "trunc",
];

/// Base calls that keep a `stopifnot()` scalar fact. Each one only reads
/// its evaluated arguments: it takes no callback, quoted expression, or
/// environment, and never dispatches to project code (fact creation refuses
/// projects that define a method for any of these names). Every other call
/// may install an active or delayed binding in the caller's frame.
pub const SCALAR_FACT_SAFE_CALLS: &[&str] = &[
    "stopifnot",
    "length",
    "is.null",
    "is.na",
    "nchar",
    "identical",
    "is.character",
    "is.numeric",
    "is.logical",
    "is.integer",
    "is.double",
    "is.function",
    "is.list",
    "inherits",
    "missing",
    "stop",
];

/// Base calls that keep the frame's bindings only when every argument is a
/// character literal and the controls after `...` are literals: a literal
/// payload needs no `as.character` dispatch.
pub const LITERAL_MESSAGE_CALLS: &[&str] = &["message"];

/// Generics that the audited inert calls may dispatch internally, per the R
/// probe audit in `tests/semantic_lists.rs`. A project or imported method
/// for one of them runs during the call.
pub const FRAME_EFFECT_DISPATCH_GENERICS: &[&str] = &[
    "length",
    "is.na",
    "nchar",
    "is.numeric",
    "anyNA",
    "all",
    "Summary",
    "conditionMessage",
];

/// The dispatch closure of an audited inert base call: the members of
/// [`FRAME_EFFECT_DISPATCH_GENERICS`] it may reach. `None` for any other
/// call, including a new `SCALAR_FACT_SAFE_CALLS` member until its closure
/// is audited (`frame_inert_dispatch_closures_match_r` then fails).
pub fn frame_effect_dispatch_closure(call: &str) -> Option<&'static [&'static str]> {
    match call {
        "length" => Some(&["length"]),
        "is.na" => Some(&["is.na"]),
        "nchar" => Some(&["nchar"]),
        "is.numeric" => Some(&["is.numeric"]),
        "stopifnot" => Some(&["anyNA", "is.na", "all", "Summary"]),
        "message" => Some(&["conditionMessage"]),
        "is.null" | "identical" | "is.character" | "is.logical" | "is.integer" | "is.double"
        | "is.function" | "is.list" | "inherits" | "missing" | "stop" => Some(&[]),
        _ => None,
    }
}

/// `R6::R6Class()`'s formals, in order, so R6 generator calls match their
/// arguments the way R does (#648).
pub const R6_CLASS_FORMALS: &[&str] = &[
    "classname",
    "public",
    "private",
    "active",
    "inherit",
    "lock_objects",
    "class",
    "portable",
    "lock_class",
    "cloneable",
    "parent_env",
];

/// Single source of truth for `(methods function, first class formal)` pairs
/// that define or change an S4 class (#648, #1010).
const S4_CLASS_DEFINER_FORMALS: &[(&str, &str)] = &[
    ("setClass", "Class"),
    ("setClassUnion", "name"),
    ("setRefClass", "Class"),
    ("setOldClass", "Classes"),
    ("removeClass", "Class"),
    ("resetClass", "Class"),
    ("setValidity", "Class"),
    ("setIs", "class1"),
    ("assignClassDef", "Class"),
];

const S4_CLASS_DEFINER_NAMES: [&str; S4_CLASS_DEFINER_FORMALS.len()] = {
    let mut names = [""; S4_CLASS_DEFINER_FORMALS.len()];
    let mut i = 0;
    while i < S4_CLASS_DEFINER_FORMALS.len() {
        names[i] = S4_CLASS_DEFINER_FORMALS[i].0;
        i += 1;
    }
    names
};

/// `methods` functions that define or change the class their first formal
/// names, so a class defined once by a literal top-level `setClass()` is
/// the only definition of it (#648). See [`s4_class_definer_formal`].
pub const S4_CLASS_DEFINERS: &[&str] = &S4_CLASS_DEFINER_NAMES;

/// The first formal of an [`S4_CLASS_DEFINERS`] function: the class it
/// defines or changes.
pub fn s4_class_definer_formal(name: &str) -> Option<&'static str> {
    S4_CLASS_DEFINER_FORMALS
        .iter()
        .find_map(|&(definer, formal)| (definer == name).then_some(formal))
}

/// Names whose project binding changes how a class definition,
/// construction, or `@`/`@<-` access behaves, which S4 slot checks rely on
/// (#648).
pub const S4_SLOT_HELPERS: &[&str] = &[
    "setClass",
    "representation",
    "prototype",
    "new",
    "initialize",
    "c",
    "list",
];

/// Whether a project binding of `name` keeps S4 slot checks silent: one of
/// the [`S4_SLOT_HELPERS`], `@`, `@<-`, or an S3 `@`/`@<-` method.
pub fn is_s4_slot_helper(name: &str) -> bool {
    matches!(name, "@" | "@<-")
        || name.starts_with("@.")
        || name.starts_with("@<-.")
        || S4_SLOT_HELPERS.contains(&name)
}

/// `S7::new_class()`'s formals, in order.
pub const S7_NEW_CLASS_FORMALS: &[&str] = &[
    "name",
    "parent",
    "package",
    "properties",
    "abstract",
    "constructor",
    "validator",
];

/// `S7::new_property()`'s formals, in order.
pub const S7_NEW_PROPERTY_FORMALS: &[&str] =
    &["class", "getter", "setter", "validator", "default", "name"];

/// `methods::setClass()`'s formals, in order.
pub const SET_CLASS_FORMALS: &[&str] = &[
    "Class",
    "representation",
    "prototype",
    "contains",
    "validity",
    "access",
    "where",
    "version",
    "sealed",
    "package",
    "S3methods",
    "slots",
];

/// The [`SET_CLASS_FORMALS`] that either have their literal arguments modeled
/// by the checker (`Class`, `representation`, `prototype`, `contains`, `slots`)
/// or cannot alter the resulting slot set (`sealed`, `package`). A `setClass()`
/// call supplying only these proves its slot set; any other formal (`validity`,
/// `where`, ...) keeps the class unchecked.
pub const MODELED_SET_CLASS_FORMALS: &[&str] = &[
    "Class",
    "representation",
    "prototype",
    "contains",
    "sealed",
    "package",
    "slots",
];

/// Base functions that can bind or replace names in an existing frame
/// other than a fresh one they create (`load()` binds into its caller's
/// frame by default, `eval.parent(quote(f <- g))` into its caller's caller).
/// Also the accessors that can return the global frame, which `e$f <- g`
/// or `assign(name, g, envir = e)` can then rebind. Caller-frame handles
/// (`environment`, `parent.frame`, `sys.frames`) are deliberately left out
/// (too common to give up contracts for).
pub const BINDING_INSTALLERS: &[&str] = &[
    "load",
    "source",
    "sys.source",
    "eval.parent",
    "list2env",
    "eval",
    "evalq",
    "globalenv",
    ".GlobalEnv",
    "sys.frame",
    "as.environment",
    "pos.to.env",
    "topenv",
];

/// The complete registry. Every hardcoded semantic list must appear here.
pub fn registry() -> Vec<SemanticList> {
    vec![
        SemanticList {
            name: "BINDING_INSTALLERS",
            items: BINDING_INSTALLERS,
            check: CheckKind::ROracle,
            claim: "base functions or frames through which code can rebind a name in an existing caller or global frame",
        },
        SemanticList {
            name: "ARGUMENT_REFLECTION",
            items: ARGUMENT_REFLECTION,
            check: CheckKind::TypeshedAgreement,
            claim: "base functions that can forward a function's own arguments without naming each formal",
        },
        SemanticList {
            name: "FRAME_REFLECTION",
            items: FRAME_REFLECTION,
            check: CheckKind::ROracle,
            claim: "base, methods, or rlang functions that can reach a frame's promises without naming the formal",
        },
        SemanticList {
            name: "GUARD_SHADOWED_HEADS",
            items: GUARD_SHADOWED_HEADS,
            check: CheckKind::TypeshedAgreement,
            claim: "base heads RY124 guard indexing trusts only when unmasked (diverging stop, opt-in probes, and their wrapper heads)",
        },
        SemanticList {
            name: "BASE_MATH_FNS",
            items: BASE_MATH_FNS,
            check: CheckKind::TypeshedAgreement,
            claim: "base single-argument numeric math functions recognized by RY100 and RY122",
        },
        SemanticList {
            name: "SCALAR_FACT_SAFE_CALLS",
            items: SCALAR_FACT_SAFE_CALLS,
            check: CheckKind::TypeshedAgreement,
            claim: "base calls that read their arguments without callbacks, environments, or project dispatch",
        },
        SemanticList {
            name: "S4_CLASS_DEFINERS",
            items: S4_CLASS_DEFINERS,
            check: CheckKind::ROracle,
            claim: "methods functions whose first formal names a class they define or change",
        },
        SemanticList {
            name: "S4_SLOT_HELPERS",
            items: S4_SLOT_HELPERS,
            check: CheckKind::ROracle,
            claim: "base and methods helper names whose project binding can change S4 class definitions, construction, or slot lookup",
        },
        SemanticList {
            name: "SET_CLASS_FORMALS",
            items: SET_CLASS_FORMALS,
            check: CheckKind::ROracle,
            claim: "the formals of methods::setClass, in order",
        },
        SemanticList {
            name: "MODELED_SET_CLASS_FORMALS",
            items: MODELED_SET_CLASS_FORMALS,
            check: CheckKind::ROracle,
            claim: "setClass formals either modeled from their literal arguments or unable to alter the slot set (sealed only blocks redefinition; package only tags origin)",
        },
        SemanticList {
            name: "R6_CLASS_FORMALS",
            items: R6_CLASS_FORMALS,
            check: CheckKind::ROracle,
            claim: "the formals of R6::R6Class, in order",
        },
        SemanticList {
            name: "S7_NEW_CLASS_FORMALS",
            items: S7_NEW_CLASS_FORMALS,
            check: CheckKind::ROracle,
            claim: "the formals of S7::new_class, in order",
        },
        SemanticList {
            name: "S7_NEW_PROPERTY_FORMALS",
            items: S7_NEW_PROPERTY_FORMALS,
            check: CheckKind::ROracle,
            claim: "the formals of S7::new_property, in order",
        },
        SemanticList {
            name: "LITERAL_MESSAGE_CALLS",
            items: LITERAL_MESSAGE_CALLS,
            check: CheckKind::ROracle,
            claim: "base calls that run no project code for literal arguments unless a conditionMessage method exists",
        },
        SemanticList {
            name: "FRAME_EFFECT_DISPATCH_GENERICS",
            items: FRAME_EFFECT_DISPATCH_GENERICS,
            check: CheckKind::ROracle,
            claim: "generics the audited inert base calls dispatch internally",
        },
        SemanticList {
            name: "ENVIRONMENT_CONSTRUCTORS",
            items: ENVIRONMENT_CONSTRUCTORS,
            check: CheckKind::ROracle,
            claim: "base calls that return an environment",
        },
        SemanticList {
            name: "PLAIN_NEW_CLASSES",
            items: PLAIN_NEW_CLASSES,
            check: CheckKind::ROracle,
            claim: "methods::new returns non-object values for these builtin classes",
        },
        SemanticList {
            name: "LITERAL_CLASSES",
            items: LITERAL_CLASSES,
            check: CheckKind::ROracle,
            claim: "class() of plain double, integer, character, and logical literals",
        },
        SemanticList {
            name: "CLASS_ASSIGNMENT_COERCERS",
            items: CLASS_ASSIGNMENT_COERCERS,
            check: CheckKind::ROracle,
            claim: "singleton class replacements that can change storage, unlike multi-class vectors",
        },
        SemanticList {
            name: "OPS_PROOF_SYNTAX",
            items: OPS_PROOF_SYNTAX,
            check: CheckKind::ROracle,
            claim: "visible replacements intercept these syntax call names",
        },
        SemanticList {
            name: "OPERATORS",
            items: OPERATORS,
            check: CheckKind::ROracle,
            claim: "R operators usable as S3 generic names (Arith + Compare groups)",
        },
        SemanticList {
            name: "FFI_PRIMITIVES",
            items: FFI_PRIMITIVES,
            check: CheckKind::TypeshedAgreement,
            claim: "R foreign-function-interface primitives",
        },
        SemanticList {
            name: "NAME_CARRYING_CONTAINERS",
            items: NAME_CARRYING_CONTAINERS,
            check: CheckKind::ROracle,
            claim: "containers whose named arguments become named elements",
        },
        SemanticList {
            name: "METADATA_ARGS",
            items: METADATA_ARGS,
            check: CheckKind::ROracle,
            claim: "data.frame parameters that are not columns",
        },
        SemanticList {
            name: "BUILTIN_ENVIRONMENT_BINDINGS",
            items: BUILTIN_ENVIRONMENT_BINDINGS,
            check: CheckKind::ROracle,
            claim: "Shiny server function parameters",
        },
        SemanticList {
            name: "S3_MATH_GENERICS",
            items: S3_MATH_GENERICS,
            check: CheckKind::TypeshedAgreement,
            claim: "functions whose calls dispatch through the S3 Math group generic",
        },
        SemanticList {
            name: "S3_SUMMARY_GENERICS",
            items: S3_SUMMARY_GENERICS,
            check: CheckKind::TypeshedAgreement,
            claim: "functions whose calls dispatch through the S3 Summary group generic",
        },
        SemanticList {
            name: "GROUP_GENERICS",
            items: GROUP_GENERICS,
            check: CheckKind::TypeshedAgreement,
            claim: "S3 group-generic group names declared by the base stub globals",
        },
        SemanticList {
            name: "S7_OBJECT_CONSTRUCTORS",
            items: S7_OBJECT_CONSTRUCTORS,
            check: CheckKind::ROracle,
            claim: "S7 package constructors returning callable class or generic objects",
        },
        SemanticList {
            name: "QUOTING_FORMS",
            items: QUOTING_FORMS,
            check: CheckKind::ROracle,
            claim: "call constructors that quote their language arguments",
        },
        SemanticList {
            name: "VACUOUS_MAP_FAMILY",
            items: VACUOUS_MAP_FAMILY,
            check: CheckKind::ROracle,
            claim: "elementwise map verbs applying their function once per data element in order",
        },
    ]
}

/// testthat's block verbs, which evaluate their code block in a fresh
/// child of the caller's environment (#368).
pub(crate) fn is_testthat_block_verb(name: &str) -> bool {
    matches!(name, "test_that" | "describe" | "it")
}

/// Base dimensional calls whose result on a function value is always
/// `NULL` (RY125). `NROW`/`NCOL`/`length` are excluded: they return 1
/// for a closure, so the NULL claim would be wrong.
pub(crate) fn is_dimensional_function(name: &str) -> bool {
    matches!(name, "ncol" | "nrow" | "dim")
}

/// cli message functions whose character arguments are glue-style
/// templates evaluated in the caller's environment (RY125, #570).
/// Verbatim/code display functions (`cli_code`, `cli_verbatim`) are
/// excluded: their text is not interpolated.
pub(crate) fn is_cli_message_function(name: &str) -> bool {
    matches!(
        name,
        "cli_abort"
            | "cli_warn"
            | "cli_inform"
            | "cli_alert"
            | "cli_alert_success"
            | "cli_alert_danger"
            | "cli_alert_warning"
            | "cli_alert_info"
            | "cli_text"
            | "cli_h1"
            | "cli_h2"
            | "cli_h3"
            | "cli_li"
            | "cli_ul"
            | "cli_ol"
            | "cli_dl"
            | "cli_bullets"
            | "cli_blockquote"
            | "cli_status"
            | "cli_progress_message"
            | "cli_progress_step"
    )
}

/// Fast byte-level check for `::` without constructing a `StrSearcher`.
#[inline]
pub(crate) fn has_double_colon(name: &str) -> bool {
    let mut prev_colon = false;
    for &b in name.as_bytes() {
        if b == b':' {
            if prev_colon {
                return true;
            }
            prev_colon = true;
        } else {
            prev_colon = false;
        }
    }
    false
}

/// Fast byte-level check for `:::` without constructing a `StrSearcher`.
#[inline]
pub(crate) fn has_triple_colon(name: &str) -> bool {
    let mut run = 0u8;
    for &b in name.as_bytes() {
        if b == b':' {
            run += 1;
            if run == 3 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// Fast byte-level equivalent of `name.rsplit_once("::")`.
#[inline]
pub(crate) fn rsplit_double_colon(name: &str) -> Option<(&str, &str)> {
    let bytes = name.as_bytes();
    let mut i = bytes.len();
    while i >= 2 {
        i -= 1;
        if bytes[i] == b':' && bytes[i - 1] == b':' {
            return Some((&name[..i - 1], &name[i + 1..]));
        }
    }
    None
}

/// Extract the bare function name from a potentially qualified callee,
/// stripping any `pkg::` or `pkg:::` prefix.
#[inline]
pub(crate) fn bare_name(name: &str) -> &str {
    rsplit_double_colon(name).map_or(name, |(_, bare)| bare)
}

/// `name` without its `package::` or `package:::` prefix, or `None` when it
/// is not qualified by exactly that package.
#[inline]
pub(crate) fn strip_package<'a>(name: &'a str, package: &str) -> Option<&'a str> {
    let (prefix, bare) = rsplit_double_colon(name)?;
    (prefix.trim_suffix(':') == package).then_some(bare)
}

/// Whether a `pkg::` or `pkg:::` prefix on `name` denotes the `base` package.
#[inline]
pub(crate) fn is_base_qualified(name: &str) -> bool {
    strip_package(name, "base").is_some()
}
