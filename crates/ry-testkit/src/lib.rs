//! Shared fixture and transport mechanics for ry integration tests.

mod fixture;
mod json_rpc;
mod lsp_session;
mod observed;
mod process;

pub use fixture::{FixtureProject, install_versioned};
pub use lsp_session::{LspSession, QuiescedDiagnostics, file_uri};
pub use observed::{
    DriverError, ObservedPosition, PositionEncoding, Published, normalize_path, normalize_position,
    published_from_cli_value, published_from_lsp, published_from_lsp_diagnostics,
};
pub use process::{CliOutput, CliProcess, rscript_available, ry_binary};
