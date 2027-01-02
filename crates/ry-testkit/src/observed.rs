use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::error::Error;
use std::path::{Component, Path};

pub type DriverError = Box<dyn Error + Send + Sync + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PositionEncoding {
    /// A byte column within a UTF-8 source line.
    Utf8Byte,
    /// A Unicode scalar-value column, as emitted by the CLI.
    UnicodeScalar,
    /// A UTF-16 code-unit column, as required by LSP.
    Utf16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedPosition {
    /// Zero-based line.
    pub line: u32,
    /// Zero-based column in [`Self::encoding`].
    pub character: u32,
    pub encoding: PositionEncoding,
}

/// Make an observed path stable without resolving symlinks or requiring it to exist.
/// Absolute paths below `root` become root-relative; separators are `/` on all hosts.
pub fn normalize_path(path: impl AsRef<Path>, root: impl AsRef<Path>) -> String {
    let relative = path.as_ref().trim_prefix(root.as_ref());
    ry_core::normalize_lexical_path(relative)
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_string()),
            Component::Prefix(prefix) => Some(prefix.as_os_str().to_string_lossy().into_owned()),
            Component::CurDir | Component::RootDir => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// A diagnostic normalized to file-relative coordinates so CLI and LSP
/// output can be compared item by item.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Published {
    pub path: String,
    pub code: String,
    pub severity: String,
    pub message: String,
    pub line: u32,
    pub byte_column: u32,
}

/// Convert one `ry check --output-format json` entry into a [`Published`]
/// with byte columns, relative to `root`.
pub fn published_from_cli_value(value: &Value, root: &Path) -> Published {
    let path = value["path"].as_str().unwrap();
    let relative = normalize_path(Path::new(path), root);
    let relative = relative.trim_prefix("./").to_string();
    // Lossy, because a finding can sit in a file that is not UTF-8.
    let source = std::fs::read(root.join(&relative))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let scalar = ObservedPosition {
        line: value["line"].as_u64().unwrap() as u32 - 1,
        character: value["column"].as_u64().unwrap() as u32 - 1,
        encoding: PositionEncoding::UnicodeScalar,
    };
    let position = normalize_position(&source, &scalar).unwrap();
    Published {
        path: relative,
        code: value["code"].as_str().unwrap_or("").to_string(),
        severity: value["severity"].as_str().unwrap_or("").to_string(),
        message: value["message"].as_str().unwrap_or("").to_string(),
        line: position.line,
        byte_column: position.character,
    }
}

/// Normalize an LSP `diagnostics` array for `relative`/`source` into sorted
/// [`Published`] entries so comparison is order-independent.
pub fn published_from_lsp_diagnostics(
    diagnostics: &[Value],
    relative: &str,
    source: &str,
) -> Vec<Published> {
    let mut diags: Vec<_> = diagnostics
        .iter()
        .map(|value| {
            let start = &value["range"]["start"];
            let position = normalize_position(
                source,
                &ObservedPosition {
                    line: start["line"].as_u64().unwrap_or(0) as u32,
                    character: start["character"].as_u64().unwrap_or(0) as u32,
                    encoding: PositionEncoding::Utf16,
                },
            )
            .expect("diagnostic start position must normalize");
            Published {
                path: relative.to_string(),
                code: value["code"].as_str().unwrap_or("").to_string(),
                severity: match value["severity"].as_u64() {
                    Some(1) => "error",
                    Some(2) => "warning",
                    Some(3) => "info",
                    Some(4) => "hint",
                    _ => "unknown",
                }
                .to_string(),
                message: value["message"].as_str().unwrap_or("").to_string(),
                line: position.line,
                byte_column: position.character,
            }
        })
        .collect();
    diags.sort();
    diags
}

/// Normalize an LSP `publishDiagnostics` message into sorted [`Published`]
/// entries so comparison is order-independent.
pub fn published_from_lsp(message: &Value, path: &Path, root: &Path) -> Vec<Published> {
    let relative = normalize_path(path, root);
    let source = std::fs::read_to_string(path).unwrap_or_default();
    let diagnostics = message
        .pointer("/params/diagnostics")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    published_from_lsp_diagnostics(diagnostics, &relative, &source)
}

/// Convert a zero-based source position to a UTF-8 byte column.
///
/// This is intentionally only an encoding conversion. It does not alter code,
/// severity, message, or any other diagnostic behavior.
pub fn normalize_position(
    source: &str,
    position: &ObservedPosition,
) -> Result<ObservedPosition, DriverError> {
    let line = source
        .split('\n')
        .nth(position.line as usize)
        .ok_or_else(|| format!("line {} is outside source", position.line))?;
    let byte_column = match position.encoding {
        PositionEncoding::Utf8Byte => {
            let column = position.character as usize;
            if column > line.len() || !line.is_char_boundary(column) {
                return Err(format!("byte column {column} is not a source boundary").into());
            }
            column
        }
        PositionEncoding::UnicodeScalar => scalar_to_byte(line, position.character as usize)?,
        PositionEncoding::Utf16 => utf16_to_byte(line, position.character as usize)?,
    };
    Ok(ObservedPosition {
        line: position.line,
        character: byte_column as u32,
        encoding: PositionEncoding::Utf8Byte,
    })
}

fn scalar_to_byte(line: &str, column: usize) -> Result<usize, DriverError> {
    if column == line.chars().count() {
        return Ok(line.len());
    }
    line.char_indices()
        .nth(column)
        .map(|(offset, _)| offset)
        .ok_or_else(|| format!("scalar column {column} is outside source line").into())
}

fn utf16_to_byte(line: &str, column: usize) -> Result<usize, DriverError> {
    let mut utf16 = 0;
    for (offset, character) in line.char_indices() {
        if utf16 == column {
            return Ok(offset);
        }
        utf16 += character.len_utf16();
        if utf16 > column {
            return Err(format!("UTF-16 column {column} splits a surrogate pair").into());
        }
    }
    if utf16 == column {
        Ok(line.len())
    } else {
        Err(format!("UTF-16 column {column} is outside source line").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_scalar_and_utf16_columns_independently() {
        let source = "aé😀z\n";
        let scalar = ObservedPosition {
            line: 0,
            character: 3,
            encoding: PositionEncoding::UnicodeScalar,
        };
        let utf16 = ObservedPosition {
            line: 0,
            character: 4,
            encoding: PositionEncoding::Utf16,
        };
        assert_eq!(normalize_position(source, &scalar).unwrap().character, 7);
        assert_eq!(normalize_position(source, &utf16).unwrap().character, 7);
    }

    #[test]
    fn rejects_a_position_inside_an_astral_surrogate_pair() {
        let position = ObservedPosition {
            line: 0,
            character: 1,
            encoding: PositionEncoding::Utf16,
        };
        assert!(normalize_position("😀", &position).is_err());
    }

    #[test]
    fn paths_below_root_are_stable_and_relative() {
        assert_eq!(
            normalize_path("/tmp/project/R/x.R", "/tmp/project"),
            "R/x.R"
        );
    }
}
