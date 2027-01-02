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

/// Normalize `.` and `..` path components lexically without touching the
/// filesystem or resolving symlinks.
///
/// Leading `..` components on relative paths are preserved, while `..` above a
/// root component (`/` or a Windows drive root) is discarded.
pub fn normalize_lexical_path(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.has_root()
                    && !matches!(
                        normalized.components().next_back(),
                        Some(Component::Prefix(_))
                    )
                {
                    normalized.push(component.as_os_str());
                }
            }
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

#[cfg(test)]
mod path_tests {
    use super::normalize_lexical_path;
    use std::path::Path;

    #[test]
    fn collapses_dot_and_parent_segments_lexically() {
        assert_eq!(
            normalize_lexical_path(Path::new("/cfg/../cfg/./ry.toml")),
            Path::new("/cfg/ry.toml")
        );
        assert_eq!(
            normalize_lexical_path(Path::new("/../../a/b/../c")),
            Path::new("/a/c")
        );
        assert_eq!(
            normalize_lexical_path(Path::new("a/./b/../c")),
            Path::new("a/c")
        );
        assert_eq!(
            normalize_lexical_path(Path::new("../a/../b")),
            Path::new("../b")
        );
        assert_eq!(
            normalize_lexical_path(Path::new("../../a")),
            Path::new("../../a")
        );
    }
}
