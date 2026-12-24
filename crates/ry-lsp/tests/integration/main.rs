//! LSP integration tests. They live in one test target because each
//! `tests/*.rs` file links its own copy of the whole workspace; add new
//! suites as modules here. `server_replay.rs` stays a separate target: the
//! performance lane builds and times it alone in release mode.

mod configuration_refresh;
mod harness;
mod hover;
mod input_boundaries;
mod live_overlays_and_rbuildignore;
mod native_registration;
mod navigation;
mod open_document_eligibility;
mod protocol;
mod quick_fixes;
mod related_information;
mod script_entrypoint;
mod session_state_machine;
mod suppression_journey;
mod watched_reconciliation;
mod workspace_fidelity;
