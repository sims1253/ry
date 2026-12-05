//! Decoding R string literals, escapes, and quoted names.

/// Unquote an R string literal, handling escape sequences and raw
/// strings.
///
/// R has four string forms:
///   * plain: `"a\nb"` / `'a\nb'` -- backslash escapes are processed.
///   * raw:   `r"(a\nb)"` / `R"[...]"` / `r"[DELI](...)DELI"` -- the
///     content between the delimiters is taken literally (no escape
///     processing); the `-(...)` / `-[...]` delimiters are stripped.
///
/// Previously this code stripped only the first and last byte, which
/// silently dropped escapes (`"a\nb"` became the 4-char string
/// `a\nb`, not `a`+newline+`b`) and mishandled raw strings. Correct
/// escape processing matters because column-name matching
/// (`df$"my col"`, `list("a b" = 1)`) and `# ry:` directive parsing
/// depend on the literal value.
pub fn unquote_r_string(raw: &str) -> String {
    // Raw strings: r"(...)" , r"(...){...}", R"(...)", r"[...]", etc.
    // The opening is r/R followed by an optional dash-delimiter and a
    // ( or [. The matching close is ) or ] followed by the same
    // delimiter (reversed) and a quote.
    if let Some(rest) = raw.strip_prefix('r').or_else(|| raw.strip_prefix('R'))
        && let Some(unprocessed) = try_unwrap_raw_string(rest)
    {
        return unprocessed;
    }
    // Ordinary quoted string: process escapes.
    let bytes = raw.as_bytes();
    if bytes.len() < 2 {
        return raw.to_string();
    }
    // The text should be surrounded by quotes, but a malformed or
    // unterminated literal (discovered by fuzzing: input `n"ÿ`) can
    // leave the last byte inside a multi-byte character. Use the shared
    // boundary-safe helper so the operation never panics.
    let inner = strip_quotes_at_boundaries(raw);
    process_r_escapes(inner)
}

/// Decode a quoted R argument name. `Arg::name` retains the source token,
/// unlike `Expr::String`, so callers that use names as binding identities
/// must not compare its raw backticks or escapes with runtime names.
/// Return `None` when the tolerant escape decoder cannot prove the name.
pub fn decode_r_quoted_name(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() < 2
        || !matches!(
            (bytes[0], bytes[bytes.len() - 1]),
            (b'`', b'`') | (b'\'', b'\'') | (b'"', b'"')
        )
    {
        return None;
    }
    let inner = &raw[1..raw.len() - 1];
    // R rejects Unicode escapes inside backticks, even though ordinary
    // quoted strings accept them. An escaped backslash followed by `u`
    // is valid and must not be mistaken for a Unicode escape.
    if bytes[0] == b'`' && has_unescaped_unicode_escape(inner) {
        return None;
    }
    let decoded = unquote_r_string(raw);
    if inner.contains('\\') && decoded == inner {
        return None;
    }
    Some(decoded)
}

fn has_unescaped_unicode_escape(inner: &str) -> bool {
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            match bytes.get(i + 1) {
                Some(b'u' | b'U') => return true,
                Some(_) => i += 2,
                None => break,
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Strip the leading and trailing quote bytes from `raw`, walking back
/// to the nearest char boundary at each end so the slice never panics
/// when the token is malformed or truncated (e.g. a fuzz input like
/// `"backslash-n + multibyte char` where the trailing byte is inside
/// a multi-byte character).
///
/// Both `lower_namespace` and `unquote_r_string` call this helper so the
/// two string-stripping call sites share one boundary-safe code path.
/// Escape processing is NOT performed here; callers that need
/// R escape handling apply it to the returned slice.
fn strip_quotes_at_boundaries(raw: &str) -> &str {
    if raw.len() < 2 {
        return raw;
    }
    // Start: byte 1 (the byte after the opening quote).  The opening
    // quote is always a single ASCII byte, so byte 1 is a char boundary.
    let start = 1;
    // End: walk back from `raw.len() - 1` to the nearest preceding char
    // boundary.
    let mut end = raw.len() - 1;
    while end > start && !raw.is_char_boundary(end) {
        end -= 1;
    }
    if end < start {
        return "";
    }
    &raw[start..end]
}

/// Strip the delimiters of a raw string whose body starts after the
/// leading `r`/`R` (so `body` begins with `"` or `'` and optional dashes).
/// Returns the literal content if the matching closing delimiter is present.
fn try_unwrap_raw_string(body: &str) -> Option<String> {
    let quote = *body
        .as_bytes()
        .first()
        .filter(|&&b| b == b'"' || b == b'\'')?;
    let body = &body[1..];
    let bytes = body.as_bytes();
    let dashes = bytes.iter().take_while(|&&byte| byte == b'-').count();
    let close_bracket = match bytes.get(dashes)? {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let content_start = dashes + 1;
    let close_idx = bytes.len().checked_sub(dashes + 2)?;
    if close_idx < content_start
        || bytes[close_idx] != close_bracket
        || bytes[close_idx + 1..bytes.len() - 1] != bytes[..dashes]
        || bytes.last() != Some(&quote)
    {
        return None;
    }
    Some(body.get(content_start..close_idx)?.to_string())
}

/// Decode ordinary R string escapes when their value is representable as UTF-8.
/// Hex/octal escapes contribute bytes, while Unicode escapes contribute scalar
/// values. R rejects unknown escapes, NUL, and mixed byte/Unicode escapes; this
/// tolerant parser retains the original inner text for those cases, invalid
/// scalars (including unpaired surrogates), and byte
/// strings that cannot be represented by the AST's String.
pub(super) fn process_r_escapes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut byte_escape = false;
    let mut unicode_escape = false;
    let mut high_surrogate: Option<u32> = None;
    while i < bytes.len() {
        // A UTF-16 pair must consist of adjacent Unicode escapes. R also
        // accepts braced escapes and either Unicode escape width in a pair.
        if high_surrogate.is_some()
            && !(bytes[i] == b'\\' && matches!(bytes.get(i + 1), Some(b'u' | b'U')))
        {
            return s.to_owned();
        }
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&next) = bytes.get(i) else {
            return s.to_owned();
        };
        i += 1;
        match next {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'a' => out.push(7),
            b'"' | b'\'' | b'`' | b'\\' | b' ' => out.push(next),
            // R keeps a physical escaped newline inside a string.
            b'\n' => out.push(b'\n'),
            b'0'..=b'7' => {
                byte_escape = true;
                let mut value = u32::from(next - b'0');
                let mut digits = 1;
                while digits < 3 && bytes.get(i).is_some_and(|b| matches!(b, b'0'..=b'7')) {
                    value = value * 8 + u32::from(bytes[i] - b'0');
                    i += 1;
                    digits += 1;
                }
                if value == 0 || value > 255 {
                    return s.to_owned();
                }
                out.push(value as u8);
            }
            b'x' | b'u' | b'U' => {
                let is_byte = next == b'x';
                byte_escape |= is_byte;
                unicode_escape |= !is_byte;
                let braced = !is_byte && bytes.get(i) == Some(&b'{');
                if braced {
                    i += 1;
                }
                let max_digits = match next {
                    b'x' => 2,
                    b'u' => 4,
                    _ => 8,
                };
                let mut value = 0_u32;
                let mut digits = 0;
                while digits < max_digits && bytes.get(i).is_some_and(u8::is_ascii_hexdigit) {
                    let digit = (bytes[i] as char).to_digit(16).unwrap();
                    value = value * 16 + digit;
                    i += 1;
                    digits += 1;
                }
                if digits == 0 || value == 0 {
                    return s.to_owned();
                }
                if braced {
                    if bytes.get(i) != Some(&b'}') {
                        return s.to_owned();
                    }
                    i += 1;
                }
                if is_byte {
                    out.push(value as u8);
                } else {
                    if let Some(high) = high_surrogate.take() {
                        if !(0xDC00..=0xDFFF).contains(&value) {
                            return s.to_owned();
                        }
                        value = 0x10000 + ((high - 0xD800) << 10) + (value - 0xDC00);
                    } else if (0xD800..=0xDBFF).contains(&value) {
                        high_surrogate = Some(value);
                        continue;
                    }
                    let Some(ch) = char::from_u32(value) else {
                        return s.to_owned();
                    };
                    let mut encoded = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
                }
            }
            _ => return s.to_owned(),
        }
        if byte_escape && unicode_escape {
            return s.to_owned();
        }
    }
    if high_surrogate.is_some() {
        return s.to_owned();
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}
