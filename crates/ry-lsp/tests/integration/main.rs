//! LSP integration tests. They live in one test target because each
//! `tests/*.rs` file links its own copy of the whole workspace; add new
//! suites as modules here. `server_replay.rs` stays a separate target: the
//! performance lane builds and times it alone in release mode.

mod closed_file_suppression;
mod config_anchor;
mod configuration_refresh;
mod cross_file_shadowing;
mod diagnostic_reconciliation;
mod disk_index_admission;
mod disk_index_freshness;
mod harness;
mod hover;
mod incremental_index_budget;
mod input_boundaries;
mod live_overlays_and_rbuildignore;
mod native_registration;
mod navigation;
mod nested_package_isolation;
mod open_document_eligibility;
mod path_rule_overrides;
mod protocol;
mod protocol_contract;
mod publish_dedup;
mod quick_fixes;
mod related_information;
mod report_inputs;
mod script_entrypoint;
mod serialized_notice;
mod session_state_machine;
mod suppression_journey;
mod typehint_adoption;
mod watched_closed_publish;
mod watched_reconciliation;
mod workspace_fidelity;
