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

/// Which claims of a [`FunctionSig`](crate::FunctionSig) are degraded:
/// return type claims, parameter type claims, or both.
#[derive(Clone, Debug)]
struct DegradedClaims {
    return_type: bool,
    params: bool,
    used: Arc<AtomicBool>,
}

/// The degraded mark on a [`FunctionSig`](crate::FunctionSig): absent on
/// an audited signature, and on a degraded one the degraded claim mask plus
/// a flag shared by the whole degraded stub set, which every read of a
/// degraded claim sets. Marks never take part in equality.
#[derive(Clone, Debug, Default)]
pub struct DegradedMark(Option<DegradedClaims>);

impl DegradedMark {
    fn all(used: &Arc<AtomicBool>) -> Self {
        Self(Some(DegradedClaims {
            return_type: true,
            params: true,
            used: Arc::clone(used),
        }))
    }

    fn claims(return_type: bool, params: bool, used: &Arc<AtomicBool>) -> Self {
        if !return_type && !params {
            return Self(None);
        }
        Self(Some(DegradedClaims {
            return_type,
            params,
            used: Arc::clone(used),
        }))
    }

    pub(crate) fn consult_return(&self) -> bool {
        self.0.as_ref().is_some_and(|claims| {
            if claims.return_type {
                claims.used.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        })
    }

    pub(crate) fn consult_params(&self) -> bool {
        self.0.as_ref().is_some_and(|claims| {
            if claims.params {
                claims.used.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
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
            sig.degraded = DegradedMark::all(used);
        }
        stub
    }

    /// This stub with every claim whose provenance falls below `min_tier`
    /// marked degraded using the same [`DegradedMark`] mechanism (#994).
    ///
    /// Returns `None` when every function and S3 method entry already meets
    /// `min_tier` for both return and parameter claims. Otherwise returns a
    /// cloned stub with `stub.degraded = true` (so it does not count as a user
    /// stub) and per-signature claim masks; each read of a degraded claim sets
    /// `used`.
    pub fn degraded_below_trust(
        &self,
        min_tier: crate::ProvenanceTier,
        used: &Arc<AtomicBool>,
    ) -> Option<Typeshed> {
        let stub_default = self.provenance.unwrap_or_default();
        let any_degraded = self
            .functions
            .values()
            .chain(self.s3_methods.values())
            .any(|sig| {
                sig.return_provenance(stub_default) < min_tier
                    || sig.params_provenance(stub_default) < min_tier
            });
        if !any_degraded {
            return None;
        }
        let mut stub = self.clone();
        stub.degraded = true;
        for sig in stub
            .functions
            .values_mut()
            .chain(stub.s3_methods.values_mut())
        {
            let degrade_return = sig.return_provenance(stub_default) < min_tier;
            let degrade_params = sig.params_provenance(stub_default) < min_tier;
            sig.degraded = DegradedMark::claims(degrade_return, degrade_params, used);
        }
        Some(stub)
    }

    /// Count functions and S3 methods by their effective return and parameter
    /// provenance tiers (#994), for `ry explain typeshed`.
    pub fn provenance_summary(&self) -> crate::ProvenanceSummary {
        let stub_default = self.provenance.unwrap_or_default();
        let mut summary = crate::ProvenanceSummary::default();
        for sig in self.functions.values().chain(self.s3_methods.values()) {
            summary.record_entry(
                sig.return_provenance(stub_default),
                sig.params_provenance(stub_default),
            );
        }
        summary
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
        assert!(
            !stub.degraded
                && !stub.functions["f"].is_return_degraded()
                && !stub.functions["f"].are_params_degraded()
        );
        let degraded = stub.degraded(&used);
        assert!(!used.load(Ordering::Relaxed));
        assert!(
            degraded.degraded
                && degraded.functions["f"].is_return_degraded()
                && degraded.functions["f"].are_params_degraded()
        );
        // Reading the mark records the use.
        assert!(used.load(Ordering::Relaxed));
        let mut unmarked = degraded.clone();
        unmarked.degraded = false;
        unmarked.functions.get_mut("f").unwrap().degraded = DegradedMark::default();
        assert!(
            !unmarked.functions["f"].is_return_degraded()
                && !unmarked.functions["f"].are_params_degraded()
        );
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

    #[test]
    fn claim_specific_trust_degradation_respects_tiers_and_summary() {
        let stub: Typeshed = serde_json::from_str(
            r#"{
                "schema_version": "2",
                "package": "demo",
                "version": "0.1.0",
                "provenance": "formals-audited",
                "functions": {
                    "fully_audited": {
                        "params": [{"name": "x", "type": {"mode": "integer", "length": "1"}}],
                        "return": {"mode": "integer", "length": "1"},
                        "provenance": "audited"
                    },
                    "return_audited": {
                        "params": [{"name": "x", "type": {"mode": "integer", "length": "1"}}],
                        "return": {"mode": "integer", "length": "1"},
                        "provenance": {"return": "audited"}
                    },
                    "inherited_formals": {
                        "params": ["x"],
                        "return": {"mode": "character", "length": "1"}
                    },
                    "explicit_authored": {
                        "params": ["x"],
                        "return": {"mode": "character", "length": "1"},
                        "provenance": "authored"
                    }
                }
            }"#,
        )
        .unwrap();

        let summary = stub.provenance_summary();
        assert_eq!(summary.return_claims.audited, 2);
        assert_eq!(summary.return_claims.formals_audited, 1);
        assert_eq!(summary.return_claims.authored, 1);
        assert_eq!(summary.param_claims.audited, 1);
        assert_eq!(summary.param_claims.formals_audited, 2);
        assert_eq!(summary.param_claims.authored, 1);

        // Authored threshold degrades nothing.
        let used_authored = Arc::new(AtomicBool::new(false));
        assert!(
            stub.degraded_below_trust(crate::ProvenanceTier::Authored, &used_authored)
                .is_none()
        );

        // Formals-audited threshold degrades only `explicit_authored`.
        let used_formals = Arc::new(AtomicBool::new(false));
        let deg_formals = stub
            .degraded_below_trust(crate::ProvenanceTier::FormalsAudited, &used_formals)
            .expect("explicit_authored should degrade");
        assert!(deg_formals.degraded);
        for name in ["fully_audited", "return_audited", "inherited_formals"] {
            assert!(!deg_formals.functions[name].is_return_degraded());
            assert!(!deg_formals.functions[name].are_params_degraded());
        }
        assert!(!used_formals.load(Ordering::Relaxed));
        assert!(deg_formals.functions["explicit_authored"].is_return_degraded());
        assert!(used_formals.load(Ordering::Relaxed));

        // Audited threshold preserves `return_audited`'s return type while
        // degrading its parameter types.
        let used_audited = Arc::new(AtomicBool::new(false));
        let deg_audited = stub
            .degraded_below_trust(crate::ProvenanceTier::Audited, &used_audited)
            .expect("non-audited entries should degrade");
        assert!(!deg_audited.functions["fully_audited"].is_return_degraded());
        assert!(!deg_audited.functions["fully_audited"].are_params_degraded());
        assert!(!deg_audited.functions["return_audited"].is_return_degraded());
        assert!(!used_audited.load(Ordering::Relaxed));
        assert!(deg_audited.functions["return_audited"].are_params_degraded());
        assert!(used_audited.load(Ordering::Relaxed));
        assert!(deg_audited.functions["inherited_formals"].is_return_degraded());
        assert!(deg_audited.functions["inherited_formals"].are_params_degraded());

        // Equal totals on disjoint claim-specific entries must not report uniform.
        let disjoint: Typeshed = serde_json::from_str(
            r#"{
                "schema_version": "2",
                "package": "disjoint",
                "version": "0.1.0",
                "functions": {
                    "ret_only": {
                        "params": ["x"],
                        "return": {"mode": "integer", "length": "1"},
                        "provenance": {"return": "audited"}
                    },
                    "params_only": {
                        "params": ["x"],
                        "return": {"mode": "integer", "length": "1"},
                        "provenance": {"params": "audited"}
                    }
                }
            }"#,
        )
        .unwrap();
        let disjoint_summary = disjoint.provenance_summary();
        assert_eq!(
            disjoint_summary.return_claims,
            disjoint_summary.param_claims
        );
        assert!(!disjoint_summary.all_entries_uniform);
    }
}
