//! Version drift between an installed package and the version its
//! embedded stub was audited against (#811).
//!
//! r-typeshed audits each stub against one installed release, recorded in
//! its `upstream-versions.json` (vendored beside the stubs). A user whose
//! installed release is far from that one may have a package whose return
//! types changed, so ry degrades the stub: [`Typeshed::degraded`] marks
//! every signature so the checker evaluates calls exactly as before but
//! takes no result type and no parameter type from them. The checker's
//! project keeps only the findings the audited stubs also produce, so drift
//! can only make ry check less.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::Typeshed;

/// The audited releases, `upstream-versions.json` of the vendored snapshot.
const UPSTREAM_VERSIONS: &str = include_str!("../upstream-versions.json");

/// How far two releases are apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DriftLevel {
    /// Same major version, different minor version.
    Minor,
    /// Different major version.
    Major,
}

impl DriftLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minor => "minor",
            Self::Major => "major",
        }
    }
}

/// The release the embedded stub for `package` was audited against.
/// `None` for a package without one, or one the snapshot does not list.
pub fn audited_version(package: &str) -> Option<&'static str> {
    static VERSIONS: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    VERSIONS
        .get_or_init(|| {
            serde_json::from_str(UPSTREAM_VERSIONS)
                .unwrap_or_else(|error| panic!("embedded upstream-versions.json: {error}"))
        })
        .get(package)
        .map(String::as_str)
}

/// How far `installed` is from `audited`, or `None` when they share a
/// major and minor version or either one does not start with two numeric
/// components (`1.2`, `1.2.3`, `1.2-3`).
pub fn drift_level(audited: &str, installed: &str) -> Option<DriftLevel> {
    let (audited, installed) = (release(audited)?, release(installed)?);
    if audited.0 != installed.0 {
        Some(DriftLevel::Major)
    } else if audited.1 != installed.1 {
        Some(DriftLevel::Minor)
    } else {
        None
    }
}

/// The major and minor components of an R package version.
fn release(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.trim().split(['.', '-']);
    let mut number = || -> Option<u64> {
        let part = parts.next()?;
        (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    Some((number()?, number()?))
}

/// The degraded mark on a [`FunctionSig`](crate::FunctionSig): absent on
/// an audited signature, and on a degraded one a flag shared by the whole
/// degraded stub set, which every read of the mark sets. Marks never take
/// part in equality.
#[derive(Clone, Debug, Default)]
pub struct DegradedMark(Option<Arc<AtomicBool>>);

impl DegradedMark {
    pub(crate) fn consult(&self) -> bool {
        self.0.as_ref().is_some_and(|used| {
            used.store(true, Ordering::Relaxed);
            true
        })
    }
}

impl PartialEq for DegradedMark {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for DegradedMark {}

impl Typeshed {
    /// This stub with every function and S3 method signature marked
    /// `degraded`: a call still binds, matches formals, evaluates and
    /// forces arguments, applies data masks and schema effects, walks
    /// callbacks, narrows, and diverges as the stub says, but its result
    /// type is unknown (a data frame keeps only its class) and its
    /// parameter types, assertion targets and callback result modes are
    /// not reported. Dataset types stay as audited. The stub itself is
    /// marked too, so it never counts as a user stub. Each read of a mark
    /// sets `used`.
    pub fn degraded(&self, used: &Arc<AtomicBool>) -> Typeshed {
        let mut stub = self.clone();
        stub.degraded = true;
        for sig in stub
            .functions
            .values_mut()
            .chain(stub.s3_methods.values_mut())
        {
            sig.degraded = DegradedMark(Some(Arc::clone(used)));
        }
        stub
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_vendored_stub_has_an_audited_version() {
        for package in crate::known_packages().chain(["base"]) {
            assert!(audited_version(package).is_some(), "{package}");
        }
        assert_eq!(audited_version("not-a-package"), None);
    }

    #[test]
    fn drift_compares_major_and_minor_components() {
        assert_eq!(drift_level("1.2.1", "1.2.9"), None);
        assert_eq!(drift_level("1.2.1", "1.2"), None);
        assert_eq!(drift_level("1.18.6.1", "1.18-2"), None);
        assert_eq!(drift_level("1.2.1", "1.3.0"), Some(DriftLevel::Minor));
        assert_eq!(drift_level("1.2.1", "2.0.0"), Some(DriftLevel::Major));
        assert_eq!(drift_level("4.0.3", "3.5.2"), Some(DriftLevel::Major));
        // Unreadable versions never drift.
        for (audited, installed) in [
            ("1.2.1", ""),
            ("1.2.1", "2"),
            ("1.2.1", "dev"),
            ("x", "2.0"),
        ] {
            assert_eq!(drift_level(audited, installed), None, "{installed}");
        }
    }

    #[test]
    fn a_degraded_stub_changes_nothing_but_its_marks() {
        let stub: Typeshed = serde_json::from_str(
            r#"{"schema_version":"2","package":"p","version":"0.0.1","functions":{
                "f":{"params":[{"name":"x","type":{"mode":"character","length":"1"}},"y"],
                     "return":{"mode":"integer","length":"1"},
                     "eval":{"y":"data_mask"},"schema_effect":"preserve"}}}"#,
        )
        .unwrap();
        let used = Arc::new(AtomicBool::new(false));
        assert!(!stub.degraded && !stub.functions["f"].is_degraded());
        let degraded = stub.degraded(&used);
        assert!(!used.load(Ordering::Relaxed));
        assert!(degraded.degraded && degraded.functions["f"].is_degraded());
        // Reading the mark records the use.
        assert!(used.load(Ordering::Relaxed));
        let mut unmarked = degraded.clone();
        unmarked.degraded = false;
        unmarked.functions.get_mut("f").unwrap().degraded = DegradedMark::default();
        assert!(!unmarked.functions["f"].is_degraded());
        assert_eq!(
            serde_json::to_value(&unmarked).unwrap(),
            serde_json::to_value(&stub).unwrap()
        );
        assert_eq!(unmarked.functions, stub.functions);
        // It replaces the embedded stub without counting as a user stub.
        let stubs = BTreeMap::from([("p".to_string(), degraded), ("q".to_string(), stub.clone())]);
        assert!(!crate::has_user_stub(&stubs, "p"));
        assert!(crate::has_user_stub(&stubs, "q"));
        assert!(!crate::has_user_stub(&stubs, "r"));
    }
}
