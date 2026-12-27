//! [`Length`]: what is known about a value's length.

use super::*;

/// Length of a value, as far as inference can tell. R has no scalar type;
/// "scalars" are length-1 vectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    Zero,
    One,
    /// A specific known length greater than 1.
    Known(usize),
    /// Length unknown at compile time (function arg, dynamic computation).
    /// The value MAY be empty: nothing proves a positive lower bound, and
    /// open-world inputs (exported function formals, untracked calls)
    /// default here. Emptiness-sensitive consumers must treat this as
    /// maybe-empty; see [`Length::may_be_empty`].
    Unknown,
    /// Length unknown at compile time, but provably at least one. Split
    /// from `Unknown` so emptiness-sensitive rules (RY106, and the
    /// vacuous-`all()` work on #462) can stay silent for values that
    /// cannot be empty, while `Unknown` keeps meaning "possibly zero".
    Nonempty,
    /// Length unknown at compile time, but provably at least `n`
    /// (always `n >= 2`; lower bounds of 0 and 1 canonicalize to
    /// `Unknown` and `Nonempty` via [`Length::lower_bound`]). Split
    /// from `Nonempty` so condition-length rules (RY001/RY002) can
    /// fire under guards like `length(x) > 1L` (issue #649).
    AtLeast(usize),
}

impl Length {
    /// Whether a value of this length can be empty. Sound
    /// over-approximation: `Unknown` cannot rule out zero, which is the
    /// open-world default for parameters and untracked computations.
    pub fn may_be_empty(self) -> bool {
        self.min_possible() == 0
    }

    /// The canonical length claiming only "at least `n`": 0 is no
    /// information (`Unknown`), 1 is `Nonempty`, anything above is
    /// `AtLeast`.
    pub fn lower_bound(n: usize) -> Length {
        match n {
            0 => Length::Unknown,
            1 => Length::Nonempty,
            n => Length::AtLeast(n),
        }
    }

    /// The exact length, when this variant pins one (`Zero`, `One`,
    /// `Known`); `None` for bounds and `Unknown`.
    pub fn exact(self) -> Option<usize> {
        match self {
            Length::Zero => Some(0),
            Length::One => Some(1),
            Length::Known(n) => Some(n),
            Length::Unknown | Length::Nonempty | Length::AtLeast(_) => None,
        }
    }

    /// The smallest length this variant allows.
    pub fn min_possible(self) -> usize {
        match self {
            Length::Zero | Length::Unknown => 0,
            Length::One | Length::Nonempty => 1,
            Length::Known(n) | Length::AtLeast(n) => n,
        }
    }

    /// Least upper bound at a control-flow merge. Equal lengths keep
    /// their precision; an exact length joined with a different one
    /// keeps the weaker lower bound (`Known(3)` with `Known(2)` is
    /// `AtLeast(2)`) instead of collapsing to `Unknown`.
    pub fn join(self, other: Length) -> Length {
        if self == other {
            return self;
        }
        if let (Some(a), Some(b)) = (self.exact(), other.exact())
            && a == b
        {
            // `One` and `Known(1)` spell the same exact length. Return one
            // spelling for both orders so the join is commutative.
            return match a {
                0 => Length::Zero,
                1 => Length::One,
                n => Length::Known(n),
            };
        }
        Length::lower_bound(self.min_possible().min(other.min_possible()))
    }

    /// Whether every length this variant allows is above one
    /// (`Known(n > 1)` or a lower bound of two or more).
    pub fn proven_above_one(self) -> bool {
        self.min_possible() > 1
    }

    /// Strengthen this length with a proven lower bound of `n` (a
    /// passing `length(x) > k` guard). Exact lengths already say
    /// everything, so they stay — including when they contradict the
    /// bound, where the guarded branch is simply unreachable.
    pub fn refine_at_least(self, n: usize) -> Length {
        if self.exact().is_some() {
            return self;
        }
        Length::lower_bound(self.min_possible().max(n))
    }

    /// Length of a binary op's result given the operands' lengths,
    /// following R's vector-recycling rule.
    pub fn binary(self, other: Length) -> Length {
        use Length::*;
        match (self, other) {
            // `Known(0)` (as from `c(integer())`) is empty too.
            (Zero | Known(0), _) | (_, Zero | Known(0)) => Zero,
            (One, x) | (x, One) => x,
            // R recycles to max(a, b). The checker separately reports the
            // warning case where neither length divides the other.
            (Known(a), Known(b)) => Known(a.max(b)),
            // A lower-bounded operand recycled against a proven-nonempty
            // one keeps the stronger lower bound: max of the two lengths
            // is at least the bounded length.
            (AtLeast(a), AtLeast(b)) => AtLeast(a.max(b)),
            (AtLeast(a), Known(b)) | (Known(b), AtLeast(a)) => AtLeast(a.max(b)),
            (AtLeast(a), Nonempty) | (Nonempty, AtLeast(a)) => AtLeast(a),
            // A proven-nonempty operand keeps the maximum at least one
            // whenever the other operand is not empty.
            (Nonempty, Known(_)) | (Known(_), Nonempty) | (Nonempty, Nonempty) => Nonempty,
            // A possibly-empty operand can make the recycled result empty.
            (Nonempty, Unknown)
            | (Unknown, Nonempty)
            | (Known(_), Unknown)
            | (Unknown, Known(_))
            | (AtLeast(_), Unknown)
            | (Unknown, AtLeast(_))
            | (Unknown, Unknown) => Unknown,
        }
    }
}

impl fmt::Display for Length {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Length::Zero => f.write_str("0"),
            Length::One => f.write_str("1"),
            Length::Known(n) => write!(f, "{n}"),
            Length::Unknown => f.write_str("?"),
            Length::Nonempty => f.write_str("1+"),
            Length::AtLeast(n) => write!(f, "{n}+"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn may_be_empty_treats_known_zero_and_at_least_zero_as_empty() {
        assert!(Length::Zero.may_be_empty());
        assert!(Length::Known(0).may_be_empty());
        assert!(Length::Unknown.may_be_empty());
        assert!(Length::AtLeast(0).may_be_empty());

        assert!(!Length::One.may_be_empty());
        assert!(!Length::Known(1).may_be_empty());
        assert!(!Length::Known(2).may_be_empty());
        assert!(!Length::Nonempty.may_be_empty());
        assert!(!Length::AtLeast(1).may_be_empty());
        assert!(!Length::AtLeast(2).may_be_empty());
    }

    #[test]
    fn proven_above_one_requires_lower_bound_above_one() {
        assert!(!Length::Zero.proven_above_one());
        assert!(!Length::One.proven_above_one());
        assert!(!Length::Known(0).proven_above_one());
        assert!(!Length::Known(1).proven_above_one());
        assert!(!Length::Unknown.proven_above_one());
        assert!(!Length::Nonempty.proven_above_one());
        assert!(!Length::AtLeast(0).proven_above_one());
        assert!(!Length::AtLeast(1).proven_above_one());

        assert!(Length::Known(2).proven_above_one());
        assert!(Length::AtLeast(2).proven_above_one());
        assert!(Length::AtLeast(5).proven_above_one());
    }
}
