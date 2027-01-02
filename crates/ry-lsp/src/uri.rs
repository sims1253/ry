//! Conversion between `lsp_types::Uri` (`fluent_uri::Uri<String>`) and
//! filesystem paths.
//!
//! `lsp-types` 0.96+ replaced `url::Url` with `fluent_uri::Uri`, which does
//! not implement `file://` <-> `PathBuf` conversion. These helpers delegate
//! that mapping to `url::Url` so Windows drive letters, UNC paths, and Unix
//! percent-encoding keep the exact behavior `ry-lsp` previously relied on.

use lsp_types::Uri;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Parse a URI string into an `lsp_types::Uri`.
pub(crate) fn parse_uri(value: &str) -> Option<Uri> {
    Uri::from_str(value).ok()
}

/// Convert an `lsp_types::Uri` to a filesystem path when it is a valid
/// `file://` URI.
pub(crate) fn uri_to_file_path(uri: &Uri) -> Option<PathBuf> {
    url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()
}

/// Convert an `url::Url` to an RFC 3986 `lsp_types::Uri`.
///
/// WHATWG `url::Url::from_file_path` leaves `[` and `]` (and a few other
/// characters) unencoded in path segments, which `fluent_uri` strictly
/// rejects as invalid RFC 3986. Encode those bytes in the path so paths
/// like `config/custom[1].toml` round-trip cleanly.
fn url_to_uri(url: &url::Url) -> Option<Uri> {
    let raw = url.as_str();
    if let Some(uri) = parse_uri(raw) {
        return Some(uri);
    }
    let encoded = percent_encode_non_rfc3986_path(raw);
    parse_uri(&encoded)
}

fn percent_encode_non_rfc3986_path(raw: &str) -> String {
    let (head, rest) = match raw.find("://") {
        Some(idx) => {
            let after_scheme = idx + 3;
            match raw[after_scheme..].find('/') {
                Some(slash) => raw.split_at(after_scheme + slash),
                None => return raw.to_string(),
            }
        }
        None => return raw.to_string(),
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(head);
    let mut in_path = true;
    for byte in rest.bytes() {
        if in_path && (byte == b'?' || byte == b'#') {
            in_path = false;
        }
        let allowed = !in_path
            || byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'%'
                    | b'/'
                    | b':'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        if allowed {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Convert an absolute filesystem path to a `file://` `lsp_types::Uri`.
pub(crate) fn file_path_to_uri(path: &Path) -> Option<Uri> {
    let url = url::Url::from_file_path(path).ok()?;
    url_to_uri(&url)
}

/// Convert an absolute directory path to a trailing-slash `file://`
/// `lsp_types::Uri`, matching `url::Url::from_directory_path`.
pub(crate) fn dir_path_to_uri(path: &Path) -> Option<Uri> {
    let url = url::Url::from_directory_path(path).ok()?;
    url_to_uri(&url)
}

/// The last path segment of a URI's path component (the file name for
/// `file://` URIs, or the trailing segment for non-file URIs).
pub(crate) fn uri_file_name(uri: &Uri) -> Option<&str> {
    uri.path().as_str().rsplit('/').next()
}

/// The URI for a display path. Non-file keys such as `untitled:` URIs
/// parse back as themselves.
pub(crate) fn path_to_uri(path: &str) -> Uri {
    file_path_to_uri(Path::new(path)).unwrap_or_else(|| {
        parse_uri(path)
            .unwrap_or_else(|| parse_uri("file:///unknown").expect("static fallback URI"))
    })
}

/// The display path the checker and the disk index key a URI by. A
/// non-UTF-8 filename becomes lossy. A non-file URI keys by its own text.
pub(crate) fn uri_to_path(uri: &Uri) -> String {
    uri_to_file_path(uri)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| uri.as_str().to_string())
}

/// Remove dot segments (`config/../config` becomes `config`) and Windows
/// verbatim prefixes (`\\?\C:\...`, `\\?\UNC\...`) without touching the
/// filesystem, matching the clean paths client event URIs report.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    // Strip the verbatim prefix first: on Windows `Path::components` treats `.`
    // and `..` inside `\\?\` paths as ordinary components, so normalizing before
    // stripping would leave dot segments behind.
    let plain = strip_windows_verbatim_prefix(path);
    ry_core::normalize_lexical_path(&plain)
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    const VERBATIM_UNC: &[u8] = br"\\?\unc\";
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };
    if raw.len() >= VERBATIM_UNC.len()
        && raw.as_bytes()[..VERBATIM_UNC.len()].eq_ignore_ascii_case(VERBATIM_UNC)
    {
        return PathBuf::from(format!(r"\\{}", &raw[VERBATIM_UNC.len()..]));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trip_preserves_spaces_and_special_chars() {
        let dir = if cfg!(windows) {
            Path::new(r"C:\work\my folder\sub")
        } else {
            Path::new("/tmp/my folder/sub")
        };
        let file = dir.join("script 100%[1].R");
        let uri = file_path_to_uri(&file).expect("valid file URI");
        assert_eq!(uri_to_file_path(&uri).as_deref(), Some(file.as_path()));
        assert_eq!(uri_file_name(&uri), Some("script%20100%25%5B1%5D.R"));
        assert!(dir_path_to_uri(dir).unwrap().as_str().ends_with('/'));
    }

    #[test]
    fn non_file_uri_falls_back_to_its_own_text() {
        let uri = parse_uri("untitled:Untitled-1").unwrap();
        assert!(uri_to_file_path(&uri).is_none());
        assert_eq!(uri_to_path(&uri), "untitled:Untitled-1");
        assert_eq!(path_to_uri("untitled:Untitled-1"), uri);
    }

    #[test]
    fn normalize_path_collapses_dot_segments() {
        let raw = if cfg!(windows) {
            Path::new(r"C:\cfg\..\cfg\ry.toml")
        } else {
            Path::new("/cfg/../cfg/ry.toml")
        };
        let expected = if cfg!(windows) {
            Path::new(r"C:\cfg\ry.toml")
        } else {
            Path::new("/cfg/ry.toml")
        };
        assert_eq!(normalize_path(raw), expected);
    }

    #[test]
    fn strips_windows_verbatim_prefixes_case_insensitively() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\work\base.json")),
            Path::new(r"C:\work\base.json")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\base.json")),
            Path::new(r"\\server\share\base.json")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\Unc\server\share\base.json")),
            Path::new(r"\\server\share\base.json")
        );
        if cfg!(windows) {
            assert_eq!(
                normalize_path(Path::new(r"\\?\C:\cfg\..\cfg\ry.toml")),
                Path::new(r"C:\cfg\ry.toml")
            );
        }
    }
}
