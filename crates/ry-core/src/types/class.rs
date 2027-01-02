//! [`ClassVector`]: a value's known `class` attribute.

use super::*;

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

const LEN_MASK: u8 = 0x07;
const KNOWN_BIT: u8 = 0x08;
const GUARDED_BIT: u8 = 0x10;
const OPENNESS_SHIFT: u8 = 5;
const OPENNESS_MASK: u8 = 0x60;
const STORAGE_PROXY_BIT: u8 = 0x80;

#[inline]
pub(crate) const fn pack_flags(
    len: u8,
    known: bool,
    guarded: bool,
    openness: ClassOpenness,
    storage_proxy: bool,
) -> u8 {
    let openness_bits = match openness {
        ClassOpenness::Exact => 0,
        ClassOpenness::Prefix => 1,
        ClassOpenness::Contains => 2,
    };
    (len & LEN_MASK)
        | if known { KNOWN_BIT } else { 0 }
        | if guarded { GUARDED_BIT } else { 0 }
        | (openness_bits << OPENNESS_SHIFT)
        | if storage_proxy { STORAGE_PROXY_BIT } else { 0 }
}

#[inline]
pub(crate) const fn flags_len(flags: u8) -> u8 {
    flags & LEN_MASK
}

#[inline]
pub(crate) const fn flags_known(flags: u8) -> bool {
    (flags & KNOWN_BIT) != 0
}

#[inline]
pub(crate) const fn flags_guarded(flags: u8) -> bool {
    (flags & GUARDED_BIT) != 0
}

#[inline]
pub(crate) const fn flags_openness(flags: u8) -> ClassOpenness {
    match (flags & OPENNESS_MASK) >> OPENNESS_SHIFT {
        1 => ClassOpenness::Prefix,
        2 => ClassOpenness::Contains,
        _ => ClassOpenness::Exact,
    }
}

#[inline]
pub(crate) const fn flags_storage_proxy(flags: u8) -> bool {
    (flags & STORAGE_PROXY_BIT) != 0
}

#[inline]
pub(crate) const fn flags_set_storage_proxy(flags: u8, value: bool) -> u8 {
    if value {
        flags | STORAGE_PROXY_BIT
    } else {
        flags & !STORAGE_PROXY_BIT
    }
}

#[inline]
pub(crate) const fn flags_set_guarded(flags: u8, value: bool) -> u8 {
    if value {
        flags | GUARDED_BIT
    } else {
        flags & !GUARDED_BIT
    }
}

#[inline]
pub(crate) const fn flags_set_openness(flags: u8, openness: ClassOpenness) -> u8 {
    let openness_bits = match openness {
        ClassOpenness::Exact => 0,
        ClassOpenness::Prefix => 1,
        ClassOpenness::Contains => 2,
    };
    let cleared = flags & !OPENNESS_MASK;
    flags_set_guarded(
        cleared | (openness_bits << OPENNESS_SHIFT),
        !matches!(openness, ClassOpenness::Exact),
    )
}

#[inline]
pub(crate) const fn flags_eq(a: u8, b: u8) -> bool {
    (a & !STORAGE_PROXY_BIT) == (b & !STORAGE_PROXY_BIT)
}

pub(crate) const EMPTY_CLASS_FLAGS: u8 = pack_flags(0, true, false, ClassOpenness::Exact, false);
pub(crate) const STORAGE_PROXY_CLASS_FLAGS: u8 =
    pack_flags(0, true, false, ClassOpenness::Exact, true);
pub(crate) const UNKNOWN_CLASS_FLAGS: u8 = pack_flags(0, false, false, ClassOpenness::Exact, false);

/// Heap payload for a [`ClassVector`] that carries class names or an S4
/// instance marker. Plain classless and unknown values keep `None`, avoiding
/// inline `[Option<Arc<str>>; 4]` bloat and atomic refcount operations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ClassData {
    pub(crate) names: [Option<Arc<str>>; 4],
    pub(crate) s4_instance: Option<Arc<str>>,
}

/// S3 class attribute. Up to 4 class names. Class names are held as
/// `Arc<str>` inside an optional `Arc<ClassData>` so plain classless or
/// unknown values occupy only 16 bytes with zero heap allocations and zero
/// atomic refcount traffic on clone/drop.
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
#[derive(Clone, Eq, Default)]
pub struct ClassVector {
    pub(crate) flags: u8,
    pub(crate) data: Option<Arc<ClassData>>,
}

impl fmt::Debug for ClassVector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClassVector")
            .field("names", &self.names_slice())
            .field("len", &self.len())
            .field("known", &self.known())
            .field("guarded", &self.guarded())
            .field("openness", &self.openness())
            .field("storage_proxy", &self.is_storage_proxy())
            .field(
                "s4_instance",
                &self.data.as_ref().and_then(|d| d.s4_instance.as_ref()),
            )
            .finish()
    }
}

impl PartialEq for ClassVector {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        flags_eq(self.flags, other.flags)
            && match (&self.data, &other.data) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                _ => false,
            }
    }
}

/// Borrowed view of a [`ClassVector`] stored inline on an [`RType`].
/// `Copy`, 16 bytes, and performs zero allocations or refcount operations.
#[derive(Clone, Copy, Eq)]
pub struct ClassRef<'a> {
    pub(crate) flags: u8,
    pub(crate) data: Option<&'a Arc<ClassData>>,
}

impl fmt::Debug for ClassRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClassVector")
            .field("names", &self.names_slice())
            .field("len", &self.len())
            .field("known", &self.known())
            .field("guarded", &self.guarded())
            .field("openness", &self.openness())
            .field("storage_proxy", &self.is_storage_proxy())
            .field(
                "s4_instance",
                &self.data.and_then(|d| d.s4_instance.as_ref()),
            )
            .finish()
    }
}

impl PartialEq for ClassRef<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        flags_eq(self.flags, other.flags)
            && match (self.data, other.data) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                _ => false,
            }
    }
}

impl PartialEq<ClassVector> for ClassRef<'_> {
    #[inline]
    fn eq(&self, other: &ClassVector) -> bool {
        *self == other.as_ref()
    }
}

impl PartialEq<ClassRef<'_>> for ClassVector {
    #[inline]
    fn eq(&self, other: &ClassRef<'_>) -> bool {
        self.as_ref() == *other
    }
}

impl<'a> ClassRef<'a> {
    #[inline]
    pub fn to_owned(self) -> ClassVector {
        ClassVector {
            flags: self.flags,
            data: self.data.cloned(),
        }
    }

    #[inline]
    pub fn len(self) -> u8 {
        flags_len(self.flags)
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn known(self) -> bool {
        flags_known(self.flags)
    }

    #[inline]
    pub fn guarded(self) -> bool {
        flags_guarded(self.flags)
    }

    #[inline]
    pub fn openness(self) -> ClassOpenness {
        flags_openness(self.flags)
    }

    #[inline]
    pub fn is_storage_proxy(self) -> bool {
        flags_storage_proxy(self.flags)
    }

    #[inline]
    pub fn export_known(self) -> bool {
        self.known() && !self.is_storage_proxy()
    }

    #[inline]
    pub fn exact_s4_class(self) -> Option<&'a str> {
        let data = self.data?;
        let class = data.s4_instance.as_deref()?;
        (self.known() && !self.is_empty() && data.names[0].as_deref() == Some(class))
            .then_some(class)
    }

    #[inline]
    pub fn first(self) -> Option<Arc<str>> {
        if self.is_empty() {
            None
        } else {
            self.data.and_then(|d| d.names[0].clone())
        }
    }

    #[inline]
    pub fn first_str(self) -> Option<&'a str> {
        if self.is_empty() {
            None
        } else {
            self.data.and_then(|d| d.names[0].as_deref())
        }
    }

    #[inline]
    pub fn name(self, index: usize) -> Option<&'a str> {
        if index >= usize::from(self.len()) {
            None
        } else {
            self.data.and_then(|d| d.names[index].as_deref())
        }
    }

    #[inline]
    pub fn names_slice(self) -> &'a [Option<Arc<str>>] {
        let len = usize::from(self.len());
        match self.data {
            Some(data) if len > 0 => &data.names[..len],
            _ => &[],
        }
    }

    #[inline]
    pub fn as_names(self) -> impl Iterator<Item = &'a str> {
        self.names_slice().iter().filter_map(|n| n.as_deref())
    }

    #[inline]
    pub fn contains(self, name: &str) -> bool {
        self.as_names().any(|n| n == name)
    }

    #[inline]
    pub fn is_unknown(self) -> bool {
        !self.known()
    }

    #[inline]
    pub fn is_classless(self) -> bool {
        self.known() && !self.guarded() && self.is_empty()
    }

    #[inline]
    pub fn is_exact(self) -> bool {
        self.known() && !self.guarded() && self.openness() == ClassOpenness::Exact
    }

    #[inline]
    pub fn has_known_class(self) -> bool {
        self.known() && !self.is_empty()
    }

    pub fn satisfies_exact(self, expected: &[&str]) -> Option<bool> {
        if !self.known() || self.is_empty() {
            return None;
        }
        let actual: Vec<&str> = self.as_names().collect();
        match self.openness() {
            ClassOpenness::Exact if !self.guarded() => Some(actual.as_slice() == expected),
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

    pub fn satisfies_prefix(self, expected: &[&str]) -> Option<bool> {
        if expected.is_empty() {
            return Some(true);
        }
        if !self.known() || self.is_empty() {
            return None;
        }
        let actual: Vec<&str> = self.as_names().collect();
        match self.openness() {
            ClassOpenness::Exact if !self.guarded() => {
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

    pub fn satisfies_contains(self, expected: &str) -> Option<bool> {
        if !self.known() || self.is_empty() {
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
}

impl ClassVector {
    /// Maximum number of class names stored in a `ClassVector`.
    pub const CAPACITY: usize = 4;

    #[inline]
    pub fn as_ref(&self) -> ClassRef<'_> {
        ClassRef {
            flags: self.flags,
            data: self.data.as_ref(),
        }
    }

    #[inline]
    pub fn len(&self) -> u8 {
        flags_len(self.flags)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn known(&self) -> bool {
        flags_known(self.flags)
    }

    #[inline]
    pub fn guarded(&self) -> bool {
        flags_guarded(self.flags)
    }

    #[inline]
    pub fn openness(&self) -> ClassOpenness {
        flags_openness(self.flags)
    }

    #[inline]
    pub fn is_storage_proxy(&self) -> bool {
        flags_storage_proxy(self.flags)
    }

    #[inline]
    pub fn set_storage_proxy(&mut self, value: bool) {
        self.flags = flags_set_storage_proxy(self.flags, value);
    }

    #[inline]
    pub fn set_guarded(&mut self, value: bool) {
        self.flags = flags_set_guarded(self.flags, value);
    }

    #[inline]
    pub fn clear_s4_instance(&mut self) {
        if let Some(data) = self.data.as_mut()
            && data.s4_instance.is_some()
        {
            Arc::make_mut(data).s4_instance = None;
            if self.is_empty() {
                self.data = None;
            }
        }
    }

    /// Append a class name if capacity (< 4) permits.
    pub fn push_name(&mut self, name: &str) -> bool {
        let idx = usize::from(self.len());
        if idx >= Self::CAPACITY {
            return false;
        }
        let data = Arc::make_mut(
            self.data
                .get_or_insert_with(|| Arc::new(ClassData::default())),
        );
        data.names[idx] = Some(Arc::from(name));
        self.flags = (self.flags & !LEN_MASK) | ((idx as u8 + 1) & LEN_MASK);
        true
    }

    /// A value with no class attribute set. The class is *known* to be
    /// empty (e.g. a plain atomic literal); callers may rely on this to
    /// suppress RY050 since there's nothing to dispatch on.
    #[inline]
    pub const fn empty() -> Self {
        ClassVector {
            flags: EMPTY_CLASS_FLAGS,
            data: None,
        }
    }

    /// The classless state the storage model gives an unmodeled S3 method
    /// result, marked so exported facts do not claim it is classless.
    #[inline]
    pub const fn storage_proxy() -> Self {
        ClassVector {
            flags: STORAGE_PROXY_CLASS_FLAGS,
            data: None,
        }
    }

    /// Whether exported facts may report this class vector as known.
    #[inline]
    pub fn export_known(&self) -> bool {
        self.as_ref().export_known()
    }

    /// A single-class value, e.g. `structure(x, class = "foo")`.
    pub fn single(name: &str) -> Self {
        ClassVector {
            flags: pack_flags(1, true, false, ClassOpenness::Exact, false),
            data: Some(Arc::new(ClassData {
                names: [Some(Arc::from(name)), None, None, None],
                s4_instance: None,
            })),
        }
    }

    /// The class named by a passing class test, e.g. `inherits(x, "foo")`.
    pub fn guard(name: &str) -> Self {
        ClassVector {
            flags: pack_flags(1, true, true, ClassOpenness::Contains, false),
            data: Some(Arc::new(ClassData {
                names: [Some(Arc::from(name)), None, None, None],
                s4_instance: None,
            })),
        }
    }

    /// Override the openness of a known class vector, keeping `guarded`
    /// set for any open representation (`Prefix` or `Contains`) so legacy
    /// consumers never mistake an open vector for a complete exact class list.
    #[inline]
    pub fn with_openness(mut self, openness: ClassOpenness) -> Self {
        self.flags = flags_set_openness(self.flags, openness);
        self
    }

    /// An instance of exactly the S4 class `name`, from `new("name")`.
    pub fn s4_instance(name: &str) -> Self {
        let arc: Arc<str> = Arc::from(name);
        ClassVector {
            flags: pack_flags(1, true, true, ClassOpenness::Contains, false),
            data: Some(Arc::new(ClassData {
                names: [Some(Arc::clone(&arc)), None, None, None],
                s4_instance: Some(arc),
            })),
        }
    }

    /// The exact S4 class of a `new()` instance, while the class vector
    /// still heads with it.
    #[inline]
    pub fn exact_s4_class(&self) -> Option<&str> {
        self.as_ref().exact_s4_class()
    }

    /// We couldn't determine the class at all (dynamic input). Used for
    /// `RType::unknown()` and any value whose class depends on unknown
    /// state. Distinguished from `empty()` so callers avoid emitting
    /// RY050 on values they can't reason about.
    #[inline]
    pub const fn unknown() -> Self {
        ClassVector {
            flags: UNKNOWN_CLASS_FLAGS,
            data: None,
        }
    }

    /// First class name, if any. R's S3 dispatch walks the class vector
    /// in order; for v1 we model only the first-element rule.
    #[inline]
    pub fn first(&self) -> Option<Arc<str>> {
        self.as_ref().first()
    }

    #[inline]
    pub fn first_str(&self) -> Option<&str> {
        self.as_ref().first_str()
    }

    #[inline]
    pub fn name(&self, index: usize) -> Option<&str> {
        self.as_ref().name(index)
    }

    #[inline]
    pub fn names_slice(&self) -> &[Option<Arc<str>>] {
        let len = usize::from(self.len());
        match self.data.as_deref() {
            Some(data) if len > 0 => &data.names[..len],
            _ => &[],
        }
    }

    /// Iterate over the known class names in vector order.
    #[inline]
    pub fn as_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.as_ref().as_names()
    }

    /// True if `name` is in the class vector. Mirrors R's `inherits()`.
    #[inline]
    pub fn contains(&self, name: &str) -> bool {
        self.as_ref().contains(name)
    }

    /// True if we could not determine the class at all.
    #[inline]
    pub fn is_unknown(&self) -> bool {
        self.as_ref().is_unknown()
    }

    /// Proven to carry no class attribute (not unknown, not guarded).
    #[inline]
    pub fn is_classless(&self) -> bool {
        self.as_ref().is_classless()
    }

    /// Proven to carry the exact class vector in `names[..len]` with no
    /// hidden superclasses or truncation.
    #[inline]
    pub fn is_exact(&self) -> bool {
        self.as_ref().is_exact()
    }

    /// True if the value carries a known class vector with at least
    /// one entry (i.e. S3 dispatch could plausibly target a method).
    #[inline]
    pub fn has_known_class(&self) -> bool {
        self.as_ref().has_known_class()
    }

    /// Whether this class vector satisfies exact equality with `expected`.
    /// Returns `Some(true)` if proven equal, `Some(false)` if proven unequal,
    /// and `None` when evidence is insufficient (unknown, empty explicit class
    /// where implicit classes may apply, or open tail).
    pub fn satisfies_exact(&self, expected: &[&str]) -> Option<bool> {
        self.as_ref().satisfies_exact(expected)
    }

    /// Whether this class vector starts with the leading prefix `expected`.
    /// Returns `Some(true)` if proven, `Some(false)` if proven impossible,
    /// and `None` when evidence is insufficient.
    pub fn satisfies_prefix(&self, expected: &[&str]) -> Option<bool> {
        self.as_ref().satisfies_prefix(expected)
    }

    /// Whether this class vector contains `expected` (`inherits(x, expected)`).
    /// Returns `Some(true)` if proven, `Some(false)` if proven absent (exact
    /// non-empty class vector), and `None` when evidence is insufficient.
    pub fn satisfies_contains(&self, expected: &str) -> Option<bool> {
        self.as_ref().satisfies_contains(expected)
    }

    /// Build a class vector from a slice of strings, truncating to the first 4
    /// entries and marking `ClassOpenness::Prefix` when entries were truncated.
    pub fn from_slice(names: &[&str]) -> Self {
        if names.is_empty() {
            return ClassVector::empty();
        }
        let mut data = ClassData::default();
        for (i, n) in names.iter().take(4).enumerate() {
            data.names[i] = Some(Arc::from(*n));
        }
        let len = names.len().min(4) as u8;
        let truncated = names.len() > 4;
        let openness = if truncated {
            ClassOpenness::Prefix
        } else {
            ClassOpenness::Exact
        };
        ClassVector {
            flags: pack_flags(len, true, truncated, openness, false),
            data: Some(Arc::new(data)),
        }
    }
}
