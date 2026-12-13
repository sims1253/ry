//! [`ClassVector`]: a value's known `class` attribute.

use super::*;

/// S3 class attribute. Up to 4 class names. Class names are held as
/// `Arc<str>` so a runtime-derived name (e.g. from `structure(class =
/// my_var)`) does not require a global intern table; the `Arc` is cheap
/// to clone and is released when the owning `RType` is dropped.
///
/// The `known` flag distinguishes three states:
///   * `known == true`, `len == 0`: we know there is no class attribute.
///   * `known == true`, `len > 0`: we know the class vector.
///   * `known == false`: we couldn't determine the class (do not warn).
///
/// `guarded` marks names established by a passing class test such as
/// `inherits(x, "foo")` or `is.data.frame(x)`. Such a test proves the
/// guard held, not the value's whole class vector.
///
/// `storage_proxy` marks a class that stands in for the result of an S3
/// method the checker models by storage mode only, such as a base `Ops`
/// method that falls through to the primitive (`Sys.Date() + 1`). Checks
/// keep using the stored class; exported facts report it as unknown.
/// Equality ignores the `storage_proxy` marker so it cannot change
/// inference.
///
/// `s4_instance` names the exact S4 class of a value built by a proven
/// `methods::new()` call. The class vector itself stays a guard, since S3
/// dispatch and `inherits()` also see the superclasses; the marker counts
/// only while the first class still equals it. Equality compares it, so a
/// proven instance never equals a plain guard of the same class.
/// How completely a [`ClassVector`] constrains a value's runtime `class`
/// attribute (#818).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClassOpenness {
    /// Exact class vector (no additional classes beyond `names[..len]`).
    #[default]
    Exact,
    /// Known leading prefix of the class vector (`names[..len]` are the first
    /// `len` entries, possibly followed by superclasses or truncated entries).
    Prefix,
    /// Every class in `names[..len]` appears somewhere in the class vector
    /// (as established by `inherits(x, c)` / `is.data.frame(x)`).
    Contains,
}

#[derive(Debug, Clone, Eq, Default)]
pub struct ClassVector {
    pub names: [Option<Arc<str>>; 4],
    pub len: u8,
    pub known: bool,
    pub guarded: bool,
    pub openness: ClassOpenness,
    pub storage_proxy: bool,
    pub s4_instance: Option<Arc<str>>,
}

impl PartialEq for ClassVector {
    fn eq(&self, other: &Self) -> bool {
        self.names == other.names
            && self.len == other.len
            && self.known == other.known
            && self.guarded == other.guarded
            && self.openness == other.openness
            && self.s4_instance == other.s4_instance
    }
}

impl ClassVector {
    /// A value with no class attribute set. The class is *known* to be
    /// empty (e.g. a plain atomic literal); callers may rely on this to
    /// suppress RY050 since there's nothing to dispatch on.
    pub fn empty() -> Self {
        ClassVector {
            names: [None, None, None, None],
            len: 0,
            known: true,
            guarded: false,
            openness: ClassOpenness::Exact,
            storage_proxy: false,
            s4_instance: None,
        }
    }

    /// The classless state the storage model gives an unmodeled S3 method
    /// result, marked so exported facts do not claim it is classless.
    pub fn storage_proxy() -> Self {
        ClassVector {
            storage_proxy: true,
            ..ClassVector::empty()
        }
    }

    /// Whether exported facts may report this class vector as known.
    pub fn export_known(&self) -> bool {
        self.known && !self.storage_proxy
    }

    /// A single-class value, e.g. `structure(x, class = "foo")`.
    pub fn single(name: &str) -> Self {
        ClassVector {
            names: [Some(Arc::from(name)), None, None, None],
            len: 1,
            known: true,
            guarded: false,
            openness: ClassOpenness::Exact,
            storage_proxy: false,
            s4_instance: None,
        }
    }

    /// The class named by a passing class test, e.g. `inherits(x, "foo")`.
    pub fn guard(name: &str) -> Self {
        ClassVector {
            guarded: true,
            openness: ClassOpenness::Contains,
            ..ClassVector::single(name)
        }
    }

    /// A leading-prefix class vector constraint (`<c1, c2, ...>`, #818).
    /// Marked `guarded` because the trailing superclasses are open.
    pub fn prefix(names: &[&str]) -> Self {
        ClassVector {
            guarded: true,
            openness: ClassOpenness::Prefix,
            ..ClassVector::from_slice(names)
        }
    }

    /// A membership class constraint (`inherits(x, c)`, #818).
    pub fn contains_classes(names: &[&str]) -> Self {
        ClassVector {
            guarded: true,
            openness: ClassOpenness::Contains,
            ..ClassVector::from_slice(names)
        }
    }

    /// Override the openness of a known class vector, keeping `guarded`
    /// set for any open representation (`Prefix` or `Contains`) so legacy
    /// consumers never mistake an open vector for a complete exact class list.
    pub fn with_openness(mut self, openness: ClassOpenness) -> Self {
        self.openness = openness;
        self.guarded = openness != ClassOpenness::Exact;
        self
    }

    /// An instance of exactly the S4 class `name`, from `new("name")`.
    pub fn s4_instance(name: &str) -> Self {
        ClassVector {
            s4_instance: Some(Arc::from(name)),
            ..ClassVector::guard(name)
        }
    }

    /// The exact S4 class of a `new()` instance, while the class vector
    /// still heads with it.
    pub fn exact_s4_class(&self) -> Option<&str> {
        let class = self.s4_instance.as_deref()?;
        (self.known && self.len > 0 && self.names[0].as_deref() == Some(class)).then_some(class)
    }

    /// We couldn't determine the class at all (dynamic input). Used for
    /// `RType::unknown()` and any value whose class depends on unknown
    /// state. Distinguished from `empty()` so callers avoid emitting
    /// RY050 on values they can't reason about.
    pub fn unknown() -> Self {
        ClassVector {
            names: [None, None, None, None],
            len: 0,
            known: false,
            guarded: false,
            openness: ClassOpenness::Exact,
            storage_proxy: false,
            s4_instance: None,
        }
    }

    /// First class name, if any. R's S3 dispatch walks the class vector
    /// in order; for v1 we model only the first-element rule.
    pub fn first(&self) -> Option<Arc<str>> {
        if self.len == 0 {
            None
        } else {
            self.names[0].clone()
        }
    }

    /// Iterate over the known class names in vector order.
    pub fn as_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.names
            .iter()
            .take(self.len as usize)
            .filter_map(|n| n.as_deref())
    }

    /// True if `name` is in the class vector. Mirrors R's `inherits()`.
    pub fn contains(&self, name: &str) -> bool {
        self.as_names().any(|n| n == name)
    }

    /// True if we could not determine the class at all.
    pub fn is_unknown(&self) -> bool {
        !self.known
    }

    /// Proven to carry no class attribute (not unknown, not guarded).
    pub fn is_classless(&self) -> bool {
        self.known && !self.guarded && self.len == 0
    }

    /// Proven to carry the exact class vector in `names[..len]` with no
    /// hidden superclasses or truncation.
    pub fn is_exact(&self) -> bool {
        self.known && !self.guarded && self.openness == ClassOpenness::Exact
    }

    /// True if the value carries a known class vector with at least
    /// one entry (i.e. S3 dispatch could plausibly target a method).
    pub fn has_known_class(&self) -> bool {
        self.known && self.len > 0
    }

    /// Whether this class vector satisfies exact equality with `expected`.
    /// Returns `Some(true)` if proven equal, `Some(false)` if proven unequal,
    /// and `None` when evidence is insufficient (unknown, empty explicit class
    /// where implicit classes may apply, or open tail).
    pub fn satisfies_exact(&self, expected: &[&str]) -> Option<bool> {
        if !self.known || self.len == 0 {
            return None;
        }
        let actual: Vec<&str> = self.as_names().collect();
        match self.openness {
            ClassOpenness::Exact if !self.guarded => Some(actual.as_slice() == expected),
            ClassOpenness::Prefix => {
                if expected.len() < actual.len() || actual.as_slice() != &expected[..actual.len()] {
                    Some(false)
                } else {
                    None
                }
            }
            ClassOpenness::Contains | ClassOpenness::Exact => {
                if actual.iter().any(|name| !expected.contains(name)) {
                    Some(false)
                } else {
                    None
                }
            }
        }
    }

    /// Whether this class vector starts with the leading prefix `expected`.
    /// Returns `Some(true)` if proven, `Some(false)` if proven impossible,
    /// and `None` when evidence is insufficient.
    pub fn satisfies_prefix(&self, expected: &[&str]) -> Option<bool> {
        if expected.is_empty() {
            return Some(true);
        }
        if !self.known || self.len == 0 {
            return None;
        }
        let actual: Vec<&str> = self.as_names().collect();
        match self.openness {
            ClassOpenness::Exact if !self.guarded => {
                Some(actual.len() >= expected.len() && &actual[..expected.len()] == expected)
            }
            ClassOpenness::Prefix => {
                let overlap = actual.len().min(expected.len());
                if actual[..overlap] != expected[..overlap] {
                    Some(false)
                } else if actual.len() >= expected.len() {
                    Some(true)
                } else {
                    None
                }
            }
            ClassOpenness::Contains | ClassOpenness::Exact => None,
        }
    }

    /// Whether this class vector contains `expected` (`inherits(x, expected)`).
    /// Returns `Some(true)` if proven, `Some(false)` if proven absent (exact
    /// non-empty class vector), and `None` when evidence is insufficient.
    pub fn satisfies_contains(&self, expected: &str) -> Option<bool> {
        if !self.known || self.len == 0 {
            return None;
        }
        if self.contains(expected) {
            Some(true)
        } else if self.is_exact() {
            Some(false)
        } else {
            None
        }
    }

    /// Build a class vector from a slice of strings, truncating to the first 4
    /// entries and marking `ClassOpenness::Prefix` when entries were truncated.
    pub fn from_slice(names: &[&str]) -> Self {
        if names.is_empty() {
            return ClassVector::empty();
        }
        let mut out = ClassVector::empty();
        for (i, n) in names.iter().take(4).enumerate() {
            out.names[i] = Some(Arc::from(*n));
        }
        out.len = names.len().min(4) as u8;
        out.known = true;
        if names.len() > 4 {
            out.openness = ClassOpenness::Prefix;
            out.guarded = true;
        }
        out
    }
}
