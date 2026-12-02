//! Version drift between an installed package and the version its
//! embedded stub was audited against (#811).
//!
//! r-typeshed audits each stub against one installed release, recorded in
//! its `upstream-versions.json` (vendored beside the stubs). A user whose
//! installed release is far from that one may have a package whose return
//! types changed, so ry degrades the stub: [`Typeshed::degraded`] keeps
//! every name, formal, and evaluation rule but drops type claims, and so
//! can only make ry check less.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::{FunctionSig, JsonRType, ReturnSpec, Typeshed};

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
        .get_or_init(|| serde_json::from_str(UPSTREAM_VERSIONS).unwrap_or_default())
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

/// A type that claims nothing: the stubs' own spelling of "unknown".
fn unknown() -> JsonRType {
    JsonRType {
        mode: "opaque".to_string(),
        length: "unknown".to_string(),
        na: None,
        class: Vec::new(),
        columns: BTreeMap::new(),
        note: None,
        members: Vec::new(),
    }
}

impl FunctionSig {
    /// Drop what the signature claims about values: its return type and
    /// the rules refining it, schema effects, higher-order results, and
    /// parameter types. A typed parameter stays typed, as unknown, so
    /// unknown-argument checks that require some declared parameter keep
    /// working. Names, formals, evaluation, forcing, scope effects,
    /// predicates, assertions, and `no_return` stay: dropping a narrowing
    /// could make ry check more, not less.
    fn degrade(&mut self) {
        self.return_ = ReturnSpec::Concrete(unknown());
        self.return_length = None;
        self.return_mode = None;
        self.higher_order = None;
        self.schema_effect = None;
        for param in &mut self.params {
            if param.type_.is_some() {
                param.type_ = Some(unknown());
            }
        }
    }
}

impl Typeshed {
    /// This stub with every function and S3 method signature degraded (see
    /// `FunctionSig::degrade`). Names, datasets, globals, attachments, and
    /// the partial flag are unchanged, so the same names bind.
    pub fn degraded(&self) -> Typeshed {
        let mut stub = self.clone();
        for sig in stub
            .functions
            .values_mut()
            .chain(stub.s3_methods.values_mut())
        {
            sig.degrade();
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
    fn a_degraded_stub_keeps_names_and_formals_but_claims_no_types() {
        let stub: Typeshed = serde_json::from_str(
            r#"{"schema_version":"2","package":"p","version":"0.0.1","functions":{
                "f":{"params":[{"name":"x","type":{"mode":"character","length":"1"}},"y"],
                     "return":{"mode":"integer","length":"1"},
                     "eval":{"y":"data_mask"},"schema_effect":"preserve","no_return":false},
                "g":{"params":["x"],"return":"arg0"}}}"#,
        )
        .unwrap();
        let degraded = stub.degraded();
        assert_eq!(
            degraded.functions.keys().collect::<Vec<_>>(),
            ["f", "g"],
            "names stay"
        );
        let f = &degraded.functions["f"];
        assert_eq!(
            f.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["x", "y"]
        );
        assert_eq!(f.params[0].type_, Some(unknown()));
        assert_eq!(f.params[1].type_, None);
        assert_eq!(f.return_, ReturnSpec::Concrete(unknown()));
        assert_eq!(f.schema_effect, None);
        assert_eq!(f.eval, stub.functions["f"].eval, "evaluation stays");
        assert_eq!(
            degraded.functions["g"].return_,
            ReturnSpec::Concrete(unknown())
        );
    }
}
