//! [`Mode`]: the `typeof()` kind of a value and the kind arithmetic
//! (combination, arithmetic, comparison) between kinds.

use super::*;

/// Atomic mode of an R vector, mirrors `typeof()` for vectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Logical,
    Integer,
    Double,
    Complex,
    Character,
    Raw,
    /// `list(...)`
    List,
    /// `NULL`
    Null,
    /// Closure or builtin. Opaque payload for v1.
    Function,
    /// An R environment. Attributes are shared by reference (a callee can
    /// attach a class), so an environment's class is never proven empty.
    Environment,
    /// A symbol or call: `is.language()` minus expression vectors, including
    /// formulas. One variant on purpose: the parser drops `(` and `+` over a
    /// numeric literal, so syntax cannot always tell `typeof()` "symbol" from
    /// "language".
    Language,
    /// Inference gave up: the value may be any R value. Ask the predicates
    /// below instead of matching this variant.
    Opaque,
    /// A union of two or more modes (control-flow merge of branches with
    /// incompatible types, e.g. `if (p) 1L else "a"`). The member list
    /// lives on `RType::members`, NOT on this variant (Mode is Copy and
    /// used as a HashMap key, so it carries no payload). `Mode::Union`
    /// is bypassed by the coercion ladder: `join` builds unions instead
    /// of promoting via `coerce_rank`.
    Union,
}

impl Mode {
    /// No information: the value may be anything, including a vector.
    pub const fn is_unknown(self) -> bool {
        matches!(self, Mode::Opaque)
    }

    /// One of the six atomic vector types (NULL excluded, as `is.atomic()`
    /// in R >= 4.4).
    pub const fn is_atomic(self) -> bool {
        matches!(
            self,
            Mode::Logical
                | Mode::Integer
                | Mode::Double
                | Mode::Complex
                | Mode::Character
                | Mode::Raw
        )
    }

    /// A known value without vector storage (environment, language).
    /// Functions keep their own mode.
    pub const fn is_known_non_vector(self) -> bool {
        matches!(self, Mode::Environment | Mode::Language)
    }

    /// The storage lattice models nothing about the contents: unknown, or a
    /// known non-vector kind. Proof-barrier sites use this so known kinds
    /// stay as quiet as unknown values.
    pub const fn is_unknown_or_non_vector(self) -> bool {
        self.is_unknown() || self.is_known_non_vector()
    }

    /// The value may be callable (conservative for unions).
    pub const fn may_be_function(self) -> bool {
        matches!(self, Mode::Function | Mode::Opaque | Mode::Union)
    }

    /// Resulting mode when values are combined by `c(...)`.
    /// This is distinct from arithmetic coercion: raw values promote to
    /// the other atomic mode, while functions are boxed into a list.
    pub fn combine_result(self, other: Mode) -> Mode {
        use Mode::*;
        match (self, other) {
            // `c()` dispatches internally on classed objects, and a known
            // environment or language value may carry a class.
            (Opaque | Union | Environment | Language, _)
            | (_, Opaque | Union | Environment | Language) => Opaque,
            (List | Function, _) | (_, List | Function) => List,
            (Character, _) | (_, Character) => Character,
            (Complex, _) | (_, Complex) => Complex,
            (Double, _) | (_, Double) => Double,
            (Integer, _) | (_, Integer) => Integer,
            (Logical, _) | (_, Logical) => Logical,
            (Raw, Raw | Null) | (Null, Raw) => Raw,
            (Null, Null) => Null,
        }
    }

    /// Shared numeric promotion for binary arithmetic. Division and powers
    /// require the further promotion in [`RType::arith_for`]. Returns None if the combination is
    /// not arithmetic-valid (e.g. list + double). Opaque (unknown) is
    /// permissive: an unknown operand cannot prove an error, so the
    /// result is also opaque rather than None.
    pub fn arith_result(self, other: Mode) -> Option<Mode> {
        use Mode::*;
        match (self, other) {
            // A known raw operand is never arithmetic-valid, regardless of
            // the other operand's type.
            (Raw, _) | (_, Raw) => None,
            // Opaque means "we don't know", so `opaque + "x"` stays quiet
            // (the opaque could be numeric). An environment may gain a class
            // through any function it is passed to, so it stays permissive.
            (Opaque | Environment, _) | (_, Opaque | Environment) => Some(Opaque),
            // Unions are distributed at the RType::arith layer; reaching
            // here with a Union operand is a bug. Treat conservatively as
            // opaque so a stray call doesn't panic.
            (Union, _) | (_, Union) => Some(Opaque),
            // Primitive arithmetic rejects symbols and calls, even against
            // NULL. `RType::arith_for` only gets here after ruling out a
            // classed operand that could dispatch an `Ops` method.
            (Language, _) | (_, Language) => None,
            // These modes are not arithmetic operands in R.
            (Character, _) | (_, Character) => None,
            (List, _) | (_, List) => None,
            (Function, _) | (_, Function) => None,
            // Arithmetic promotes logical values to integer. NULL affects
            // length but participates as the lowest numeric mode; NULL +
            // NULL is integer(0) in R.
            (Complex, _) | (_, Complex) => Some(Complex),
            (Double, _) | (_, Double) => Some(Double),
            (Integer, _) | (_, Integer) => Some(Integer),
            (Logical, Logical | Null) | (Null, Logical) | (Null, Null) => Some(Integer),
        }
    }

    /// Result of comparison op (`<`, `>`, `==`, ...). Always logical in R
    /// unless one side is a list / function, in which case it's an error.
    /// Opaque (unknown) is permissive: result is also opaque, not None.
    pub fn compare_result(self, other: Mode) -> Option<Mode> {
        use Mode::*;
        match (self, other) {
            // `quote(a) == "a"` compares by deparse and is TRUE.
            (Opaque | Environment | Language, _) | (_, Opaque | Environment | Language) => {
                Some(Opaque)
            }
            (Union, _) | (_, Union) => Some(Opaque),
            (List, _) | (_, List) => None,
            (Function, _) | (_, Function) => None,
            _ => Some(Logical),
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Mode::Logical => "logical",
            Mode::Integer => "integer",
            Mode::Double => "double",
            Mode::Complex => "complex",
            Mode::Character => "character",
            Mode::Raw => "raw",
            Mode::List => "list",
            Mode::Null => "NULL",
            Mode::Function => "function",
            Mode::Environment => "environment",
            Mode::Language => "language",
            Mode::Opaque => "opaque",
            Mode::Union => "union",
        };
        f.write_str(s)
    }
}
