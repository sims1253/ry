//! Shared fixture and transport mechanics for ry integration tests.

mod fixture;
mod json_rpc;
mod lsp_session;
mod observed;
mod process;

pub use fixture::{FixtureProject, install_versioned};
pub use json_rpc::JsonRpcProcess;
pub use lsp_session::{LspSession, QuiescedDiagnostics, file_uri};
pub use observed::{
    DriverError, ObservedPosition, PositionEncoding, normalize_path, normalize_position,
};
pub use process::{CliOutput, CliProcess, rscript_available};
