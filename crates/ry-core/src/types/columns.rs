//! [`ColumnSchema`]: the named elements of a list or data frame.

use super::*;

/// Schema for a record-like value (data frame, list with known shape).
/// Stores an ordered `(name, RType)` list so we can both look up by
/// name (column access) and iterate in source order (display, audit).
///
/// Stored behind an `Arc` on `RType` (see `RType::columns`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ColumnSchema {
    pub columns: Vec<(String, RType)>,
    pub complete: bool,
    /// True only for a schema constructed directly from a local `list(...)`
    /// expression.  Consumers may use this provenance for diagnostics that
    /// would be too noisy for schemas imported from stubs or transformed
    /// values.
    pub locally_constructed: bool,
}

impl ColumnSchema {
    /// Look up a column by name. Linear scan is fine; the column count
    /// is bounded by what appears literally in the source.
    pub fn get(&self, name: &str) -> Option<RType> {
        self.columns
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t.clone())
    }

    /// Whether a column named `name` exists, without cloning its type.
    pub fn contains(&self, name: &str) -> bool {
        self.columns.iter().any(|(column, _)| column == name)
    }

    /// The one column whose name starts with `name`: R's `$` on a plain
    /// list falls back to this partial match after an exact miss. `None`
    /// when no column or several match.
    pub fn unique_prefix_match(&self, name: &str) -> Option<RType> {
        let mut hits = self.columns.iter().filter(|(n, _)| n.starts_with(name));
        match (hits.next(), hits.next()) {
            (Some((_, t)), None) => Some(t.clone()),
            _ => None,
        }
    }

    /// All column names in declared order. Used for diagnostic messages.
    pub fn names(&self) -> Vec<&str> {
        self.columns.iter().map(|(n, _)| n.as_str()).collect()
    }

    /// Whether every column is a by-position `[[N]]` key, as for unnamed
    /// `list()` elements and `lapply()` result summaries.
    pub fn is_positional(&self) -> bool {
        self.columns.iter().all(|(n, _)| n.starts_with("[["))
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// If every column of this schema carries the SAME type, return that
    /// common element type. Used to type `[[N]]` extraction (and list
    /// `element()`) for homogeneous lists such as `list(1, 2, 3)` -- where
    /// `lapply` / `for` should see the unwrapped `double<1>` rather than
    /// `list<1>`. Heterogeneous or empty schemas return `None`.
    pub fn homogeneous_element_type(&self) -> Option<RType> {
        let mut columns = self.columns.iter();
        let mut common = columns.next()?.1.clone();
        for (_, ty) in columns {
            if !common.same_shape(ty) {
                return None;
            }
            common = common.merge_same_shape(ty);
        }
        Some(common)
    }
}
