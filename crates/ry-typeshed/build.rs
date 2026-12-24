//! Compress every vendored stub and generate their lazy-load table.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::DeflateEncoder;

struct Flags {
    injects: bool,
    captures_promise: bool,
    s3_methods: bool,
    partial: bool,
    network_call: bool,
    format_template: bool,
    eval: bool,
    schema_semantics: bool,
    assertion: bool,
    attaches: bool,
    datasets: bool,
}

fn has_partial_true(json: &str) -> bool {
    let bytes = json.as_bytes();
    let needle = b"\"partial\"";
    let mut start = 0;
    while let Some(pos) = json[start..].find("\"partial\"") {
        let mut idx = start + pos + needle.len();
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if bytes.get(idx) == Some(&b':') {
            idx += 1;
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            if bytes[idx..].starts_with(b"true") {
                return true;
            }
        }
        start += pos + needle.len();
    }
    false
}

fn scan_flags(json: &str) -> Flags {
    Flags {
        injects: json.contains("\"injects\""),
        captures_promise: json.contains("\"captures_promise\""),
        s3_methods: json.contains("\"s3_methods\""),
        partial: has_partial_true(json),
        network_call: json.contains("\"network_call\""),
        format_template: json.contains("\"format_template\""),
        eval: json.contains("\"eval\""),
        schema_semantics: json.contains("\"schema_effect\"")
            || json.contains("\"data_mask\"")
            || json.contains("\"tidy_select\""),
        assertion: json.contains("\"assertion\""),
        attaches: json.contains("\"attaches\""),
        datasets: json.contains("\"datasets\""),
    }
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(json: &'a str) -> Self {
        Self {
            bytes: json.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) {
        self.skip_ws();
        assert_eq!(
            self.peek(),
            Some(byte),
            "expected `{}` at {}",
            byte as char,
            self.pos
        );
        self.pos += 1;
    }

    fn parse_string(&mut self) -> String {
        self.expect(b'"');
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return out,
                b'\\' => {
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                                .expect("unicode escape");
                            self.pos += 4;
                            let code = u32::from_str_radix(hex, 16).expect("hex code");
                            out.push(char::from_u32(code).expect("valid char"));
                        }
                        other => panic!("unexpected JSON escape: {}", other as char),
                    }
                }
                _ => {
                    let start = self.pos - 1;
                    while self.pos < self.bytes.len()
                        && self.bytes[self.pos] != b'"'
                        && self.bytes[self.pos] != b'\\'
                    {
                        self.pos += 1;
                    }
                    out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).expect("UTF-8"));
                }
            }
        }
        panic!("unterminated JSON string");
    }

    fn skip_value(&mut self) {
        self.skip_ws();
        match self.peek().expect("JSON value") {
            b'"' => {
                let _ = self.parse_string();
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return;
                }
                loop {
                    let _ = self.parse_string();
                    self.expect(b':');
                    self.skip_value();
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return;
                        }
                        other => panic!("unexpected byte in object: {other:?}"),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return;
                }
                loop {
                    self.skip_value();
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return;
                        }
                        other => panic!("unexpected byte in array: {other:?}"),
                    }
                }
            }
            _ => {
                while let Some(b) = self.peek() {
                    if b.is_ascii_whitespace() || matches!(b, b',' | b'}' | b']') {
                        break;
                    }
                    self.pos += 1;
                }
            }
        }
    }
}

/// Extract function names inside top-level `"functions"` that declare a
/// non-empty `"eval"` map, returning `(all_eval_fns, captures_promise_fns)`.
/// Verified at test time against full `serde_json` parsing of every embedded
/// stub.
fn extract_eval_functions(json: &str) -> (Vec<String>, Vec<String>) {
    let mut eval_out = Vec::new();
    let mut capture_out = Vec::new();
    let mut cur = JsonCursor::new(json);
    cur.expect(b'{');
    cur.skip_ws();
    if cur.peek() == Some(b'}') {
        return (eval_out, capture_out);
    }
    loop {
        let key = cur.parse_string();
        cur.expect(b':');
        if key == "functions" {
            cur.expect(b'{');
            cur.skip_ws();
            if cur.peek() == Some(b'}') {
                cur.pos += 1;
            } else {
                loop {
                    let fn_name = cur.parse_string();
                    cur.expect(b':');
                    cur.expect(b'{');
                    cur.skip_ws();
                    let mut has_eval = false;
                    let mut has_capture = false;
                    if cur.peek() == Some(b'}') {
                        cur.pos += 1;
                    } else {
                        loop {
                            let field = cur.parse_string();
                            cur.expect(b':');
                            if field == "eval" {
                                cur.skip_ws();
                                if cur.peek() == Some(b'{') {
                                    cur.pos += 1;
                                    cur.skip_ws();
                                    if cur.peek() == Some(b'}') {
                                        cur.pos += 1;
                                    } else {
                                        has_eval = true;
                                        loop {
                                            let _ = cur.parse_string();
                                            cur.expect(b':');
                                            cur.skip_ws();
                                            if cur.peek() == Some(b'"') {
                                                let mode = cur.parse_string();
                                                if mode == "captures_promise" {
                                                    has_capture = true;
                                                }
                                            } else {
                                                cur.skip_value();
                                            }
                                            cur.skip_ws();
                                            match cur.peek() {
                                                Some(b',') => cur.pos += 1,
                                                Some(b'}') => {
                                                    cur.pos += 1;
                                                    break;
                                                }
                                                other => {
                                                    panic!("unexpected byte in eval: {other:?}")
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    cur.skip_value();
                                }
                            } else {
                                cur.skip_value();
                            }
                            cur.skip_ws();
                            match cur.peek() {
                                Some(b',') => cur.pos += 1,
                                Some(b'}') => {
                                    cur.pos += 1;
                                    break;
                                }
                                other => panic!("unexpected byte in fn sig: {other:?}"),
                            }
                        }
                    }
                    if has_eval {
                        eval_out.push(fn_name.clone());
                    }
                    if has_capture {
                        capture_out.push(fn_name);
                    }
                    cur.skip_ws();
                    match cur.peek() {
                        Some(b',') => cur.pos += 1,
                        Some(b'}') => {
                            cur.pos += 1;
                            break;
                        }
                        other => panic!("unexpected byte in functions: {other:?}"),
                    }
                }
            }
        } else {
            cur.skip_value();
        }
        cur.skip_ws();
        match cur.peek() {
            Some(b',') => cur.pos += 1,
            Some(b'}') => break,
            other => panic!("unexpected byte in top-level object: {other:?}"),
        }
    }
    (eval_out, capture_out)
}

fn stub_paths(dir: &Path, paths: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
    {
        let path = entry.expect("read vendor entry").path();
        if path.is_dir() {
            stub_paths(&path, paths);
        } else if path.extension().is_some_and(|ext| ext == "json") {
            println!("cargo:rerun-if-changed={}", path.display());
            paths.push(path);
        }
    }
}

fn emit_filtered_slice(
    out: &mut String,
    const_name: &str,
    packages: &[(&String, &Flags)],
    pred: impl Fn(&Flags) -> bool,
) {
    out.push_str(&format!("static {const_name}: &[&str] = &[\n"));
    for (name, flags) in packages {
        if pred(flags) {
            out.push_str(&format!("    {name:?},\n"));
        }
    }
    out.push_str("];\n");
}

fn main() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let mut paths = Vec::new();
    stub_paths(Path::new("vendor"), &mut paths);
    // Package names sort by byte value, uppercase first. That order sets
    // signature resolution order and enables binary search on PACKAGE_SPECS.
    let mut stems: BTreeMap<String, Flags> = BTreeMap::new();
    let mut eval_functions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut captures_promise_functions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in paths {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("UTF-8 stub name");
        let json =
            fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let json_str = std::str::from_utf8(&json)
            .unwrap_or_else(|error| panic!("UTF-8 {}: {error}", path.display()));
        let flags = scan_flags(json_str);
        if flags.eval || flags.captures_promise {
            let (eval_fns, capture_fns) = extract_eval_functions(json_str);
            if stem != "base" {
                for fn_name in eval_fns {
                    eval_functions
                        .entry(fn_name)
                        .or_default()
                        .push(stem.to_owned());
                }
            }
            for fn_name in capture_fns {
                captures_promise_functions
                    .entry(fn_name)
                    .or_default()
                    .push(stem.to_owned());
            }
        }
        assert!(
            stems.insert(stem.to_owned(), flags).is_none(),
            "duplicate vendored stub: {stem}"
        );
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&json).expect("deflate stub");
        fs::write(
            out_dir.join(format!("{stem}.json.deflate")),
            encoder.finish().expect("finish deflate"),
        )
        .expect("write compressed stub");
    }
    assert!(stems.contains_key("base"), "missing vendored stub: base");
    // Cargo keeps OUT_DIR between builds, including outputs for removed stubs.
    for entry in fs::read_dir(&out_dir).expect("read OUT_DIR") {
        let path = entry.expect("read OUT_DIR entry").path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json.deflate"))
            .is_some_and(|stem| !stems.contains_key(stem))
        {
            fs::remove_file(path).expect("remove stale compressed stub");
        }
    }
    let packages: Vec<_> = stems.iter().filter(|(name, _)| *name != "base").collect();
    let mut specs = format!(
        "static PACKAGE_SPECS: [PackageSpec; {}] = [\n",
        packages.len()
    );
    for (name, flags) in &packages {
        let blob = format!("{name}.json.deflate");
        specs.push_str(&format!(
            "PackageSpec::new({name:?}, include_bytes!({blob:?}), StubFlags {{ injects: {}, captures_promise: {}, s3_methods: {}, partial: {}, network_call: {}, format_template: {}, eval: {}, schema_semantics: {}, assertion: {}, attaches: {}, datasets: {} }}),\n",
            flags.injects,
            flags.captures_promise,
            flags.s3_methods,
            flags.partial,
            flags.network_call,
            flags.format_template,
            flags.eval,
            flags.schema_semantics,
            flags.assertion,
            flags.attaches,
            flags.datasets,
        ));
    }
    specs.push_str("];\n");
    emit_filtered_slice(&mut specs, "PACKAGES_WITH_INJECTS", &packages, |f| {
        f.injects
    });
    emit_filtered_slice(
        &mut specs,
        "PACKAGES_WITH_CAPTURES_PROMISE",
        &packages,
        |f| f.captures_promise,
    );
    emit_filtered_slice(&mut specs, "PACKAGES_WITH_S3_METHODS", &packages, |f| {
        f.s3_methods
    });
    emit_filtered_slice(&mut specs, "PACKAGES_WITH_EVAL", &packages, |f| f.eval);
    emit_filtered_slice(
        &mut specs,
        "PACKAGES_WITH_SCHEMA_SEMANTICS",
        &packages,
        |f| f.schema_semantics,
    );
    emit_filtered_slice(&mut specs, "PACKAGES_WITH_ASSERTION", &packages, |f| {
        f.assertion
    });
    specs.push_str("static EMBEDDED_EVAL_FUNCTIONS: &[(&str, &[&str])] = &[\n");
    for (fn_name, mut pkgs) in eval_functions {
        pkgs.sort();
        pkgs.dedup();
        specs.push_str(&format!("    ({fn_name:?}, &["));
        for pkg in pkgs {
            specs.push_str(&format!("{pkg:?}, "));
        }
        specs.push_str("]),\n");
    }
    specs.push_str("];\n");
    specs.push_str("static EMBEDDED_CAPTURES_PROMISE_FUNCTIONS: &[(&str, &[&str])] = &[\n");
    for (fn_name, mut pkgs) in captures_promise_functions {
        pkgs.sort();
        pkgs.dedup();
        specs.push_str(&format!("    ({fn_name:?}, &["));
        for pkg in pkgs {
            specs.push_str(&format!("{pkg:?}, "));
        }
        specs.push_str("]),\n");
    }
    specs.push_str("];\n");
    fs::write(out_dir.join("packages.rs"), specs).expect("write package table");
}
