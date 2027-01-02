//! Checker integration tests. They live in one test target because each
//! `tests/*.rs` file links its own copy of the crate; add new suites as
//! modules here. `corpus.rs`, `oracle.rs`, `perf.rs`, `semantic_lists.rs`,
//! and `vendor_snapshot.rs` stay separate targets for CI invocations and
//! snapshot naming.

mod box_imports;
mod common;
mod custom_operators;
mod declarations;
mod force_contract;
mod package_base_lookup;
mod project;
mod r6_packages;
mod readme_rule_table;
mod scalar_guard_packages;
mod script_entrypoint;
mod use_facts;
