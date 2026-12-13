//! ry-core: parsing, AST, and the R type lattice.
//! Does NOT depend on the checker; the checker depends on this.

pub mod args;
pub mod ast;
pub mod declarations;
pub mod parser;
pub mod presentation;
pub mod span;
pub mod stack;
pub mod types;
pub mod walk;

pub use ast::*;
pub use parser::{ParseError, RParser};
pub use span::Span;
pub use tree_sitter::{InputEdit, Node, Point, Tree};
pub use types::{Length, Mode, RType};

pub mod diagnostic;
pub use diagnostic::{
    BaselineDiagnostic, Confidence, FFI_PRIMITIVES, PARTIAL_STUB_BINDINGS_OPEN,
    SERIALIZED_BINDINGS_UNENUMERABLE, Severity,
};
