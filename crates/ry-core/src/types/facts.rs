//! [`ValueFacts`]: bounded facts about a value: exact numbers and NA
//! provenance.

/// What is known about an NA introduced by a coercion, as distinct from an
/// NA already present in the input. Consumers may only make definite claims
/// from `ProvenContains` or `ProvenOnly`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewNaProvenance {
    #[default]
    None,
    Possible,
    ProvenContains,
    ProvenOnly,
}

impl NewNaProvenance {
    /// The provenance of a value that is either `self` or `other`.
    pub fn join(self, other: Self) -> Self {
        use NewNaProvenance::{Possible, ProvenContains, ProvenOnly};
        match (self, other) {
            _ if self == other => self,
            (ProvenOnly | ProvenContains, ProvenOnly | ProvenContains) => ProvenContains,
            _ => Possible,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ValueFacts {
    /// Exact extrema of a fully observed numeric value, as f64 bit patterns.
    /// None means an unknown element may be present. NaN is tracked separately.
    pub numeric_bounds: Option<(u64, u64)>,
    /// Every element was observed, including literal NA/NaN elements.
    pub all_values_known: bool,
    pub prior_na: bool,
    pub new_na: NewNaProvenance,
    /// The value is the result of a primitive arithmetic operator, so it is
    /// not a function even when its mode is unknown. Only an `Ops` method
    /// that returns a closure could break this, which no package does.
    pub non_function: bool,
}

impl ValueFacts {
    /// The facts that still hold for an element or subset of a value: which
    /// NAs it may hold, but not the whole value's exact extremes.
    pub fn for_subset(self) -> Self {
        Self {
            prior_na: self.prior_na,
            new_na: match self.new_na {
                NewNaProvenance::ProvenOnly => NewNaProvenance::ProvenOnly,
                NewNaProvenance::ProvenContains | NewNaProvenance::Possible => {
                    NewNaProvenance::Possible
                }
                NewNaProvenance::None => NewNaProvenance::None,
            },
            ..Self::default()
        }
    }

    pub fn exact_number(value: f64) -> Self {
        Self {
            numeric_bounds: (!value.is_nan()).then_some((value.to_bits(), value.to_bits())),
            all_values_known: true,
            prior_na: value.is_nan(),
            new_na: NewNaProvenance::None,
            non_function: false,
        }
    }

    /// The facts that hold for a value that is either `self` or `other`.
    pub fn join(self, other: Self) -> Self {
        Self {
            numeric_bounds: (self.numeric_bounds == other.numeric_bounds)
                .then_some(self.numeric_bounds)
                .flatten(),
            all_values_known: self.all_values_known
                && other.all_values_known
                && self.numeric_bounds == other.numeric_bounds
                && self.prior_na == other.prior_na
                && self.new_na == other.new_na,
            prior_na: self.prior_na || other.prior_na,
            new_na: self.new_na.join(other.new_na),
            non_function: self.non_function && other.non_function,
        }
    }

    pub fn merge_vector(self, other: Self) -> Self {
        let numeric_bounds = match (self.numeric_bounds, other.numeric_bounds) {
            (Some((a, b)), Some((c, d))) => Some((
                f64::from_bits(a).min(f64::from_bits(c)).to_bits(),
                f64::from_bits(b).max(f64::from_bits(d)).to_bits(),
            )),
            (Some(bounds), None) if other.all_values_known => Some(bounds),
            (None, Some(bounds)) if self.all_values_known => Some(bounds),
            _ => None,
        };
        Self {
            numeric_bounds,
            all_values_known: self.all_values_known && other.all_values_known,
            prior_na: self.prior_na || other.prior_na,
            new_na: match (self.new_na, other.new_na) {
                (NewNaProvenance::ProvenOnly, NewNaProvenance::ProvenOnly) => {
                    NewNaProvenance::ProvenOnly
                }
                (NewNaProvenance::ProvenContains, _)
                | (_, NewNaProvenance::ProvenContains)
                | (NewNaProvenance::ProvenOnly, _)
                | (_, NewNaProvenance::ProvenOnly) => NewNaProvenance::ProvenContains,
                (NewNaProvenance::None, NewNaProvenance::None) => NewNaProvenance::None,
                _ => NewNaProvenance::Possible,
            },
            non_function: self.non_function && other.non_function,
        }
    }
}
