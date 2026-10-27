use serde_json::{Value, json};

/// Maximum characters kept from one rendered string. Counted in characters, not
/// bytes, so truncation never splits a code point.
const MAX_DIAGNOSTIC_CHARS: usize = 4096;

/// Input bound applied before scanning. Echoed bodies can be large; inspection is
/// linear in the input, so this keeps work bounded even under hostile payloads.
const MAX_DIAGNOSTIC_INPUT_CHARS: usize = 8 * 1024;

/// A short string inside an error echo is a classification ("invalid
/// credentials"). Longer free text has no diagnostic value and is dropped.
const MAX_CLASSIFICATION_CHARS: usize = 256;

/// Nested echoes may themselves carry escaped structures. Bound the recursion so
/// adversarial input cannot cause unbounded work.
const MAX_EMBEDDED_DEPTH: usize = 4;

const REDACTED: &str = "[REDACTED]";
const SENSITIVE_KEYS: &[&str] = &[
    "apikey",
    "token",
    "authorization",
    "password",
    "secret",
    "credentials",
    "cookie",
    "setcookie",
    "config",
    "models",
    "headers",
    "prompt",
    "command",
    "output",
    "content",
    "arguments",
    "body",
    "messages",
    "items",
    "state",
    "params",
    "payload",
];

/// Content assignments are redacted to the end of the value even when it
/// contains spaces: the whole payload is untrusted echo, not a safe label.
const CONTENT_KEYS: &[&str] = &[
    "prompt",
    "messages",
    "content",
    "body",
    "command",
    "output",
    "arguments",
    "params",
    "payload",
    "state",
    "items",
];

/// Header-style diagnostics may carry a credential after `Name:` rather than
/// after `Name=`. Only these unambiguous credential headers accept a colon;
/// ordinary prose such as `token: expired` keeps its cause summary.
const HEADER_KEYS: &[&str] = &[
    "authorization",
    "cookie",
    "setcookie",
    "credentials",
    "apikey",
    "password",
    "clientsecret",
    "accesstoken",
    "refreshtoken",
];

fn sensitive_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
    SENSITIVE_KEYS.contains(&normalized.as_str())
        || ["apikey", "token", "password", "secret"]
            .iter()
            .any(|suffix| normalized.ends_with(suffix))
}

fn content_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
    CONTENT_KEYS.contains(&normalized.as_str())
}

fn header_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
    HEADER_KEYS.contains(&normalized.as_str())
}

/// Keys whose value names a provider or protocol outcome rather than content.
/// Their values are kept only when they look like a code (see
/// [`classification_value`]); every other string in an echo is content.
const CLASSIFICATION_KEYS: &[&str] = &[
    "code",
    "type",
    "param",
    "status",
    "reason",
    "kind",
    "category",
    "classification",
    "model",
    "error",
    "errortype",
    "httpstatus",
];

fn classification_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
    CLASSIFICATION_KEYS.contains(&normalized.as_str())
}

/// A code is an identifier-shaped token (`rate_limit_exceeded`,
/// `INVALID_ARGUMENT`). Prose under the same key (`API key not valid`) is an
/// upstream message that may quote the request, so it is redacted like content.
fn classification_value(decoded: &str) -> bool {
    !decoded.is_empty()
        && decoded.chars().count() <= MAX_CLASSIFICATION_CHARS
        && !decoded.chars().any(char::is_whitespace)
        && !decoded.contains(['"', '{', '}', '=', '\\'])
}

/// Replace registered secrets. Used for user-facing diagnostics and for
/// model-visible tool feedback, where only known values are removed.
pub(super) fn redact_text(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, "[REDACTED]")
    })
}

/// Render one free-form string for the default log.
///
/// Error text is a string, and provider or SDK failures commonly append their
/// upstream body (usually JSON) after an otherwise safe classification. Treating
/// that body as plain text is what copies prompts, messages and credentials into
/// the log, so known secrets are replaced first and embedded structures are then
/// scrubbed while keys, classifications and the cause chain stay readable.
/// For any caller that renders a diagnostic for the user, [`redact_text`] remains
/// the policy: this weaker rendering is only for log output.
pub(super) fn sanitize_text(text: &str, secrets: &[String]) -> String {
    let text = redact_text(text, secrets);
    // Scan cost is linear in the capped input, so every string takes one code
    // path: no fragile per-syntax fast path that could skip a future rule.
    bound(scrub_embedded(
        &take_chars(&text, MAX_DIAGNOSTIC_INPUT_CHARS),
        0,
    ))
}

fn take_chars(text: &str, limit: usize) -> String {
    // Byte length bounds the character count from above, so short inputs skip
    // the character scan entirely. Only strings that could exceed the limit pay
    // for counting, and counting is what keeps Unicode intact.
    if text.len() <= limit {
        return text.to_owned();
    }
    text.chars().take(limit).collect()
}

fn bound(text: String) -> String {
    take_chars(&text, MAX_DIAGNOSTIC_CHARS)
}

fn scrub_embedded(text: &str, depth: usize) -> String {
    if depth > MAX_EMBEDDED_DEPTH {
        // Fail closed: structure nested past the inspection limit is untrusted,
        // not evidence that the content is safe.
        return REDACTED.into();
    }
    let text = scrub_json_values(text, depth);
    scrub_assignments(&text)
}

/// Redact values of JSON-like pairs embedded in free text.
///
/// The input need not be valid JSON: a sensitive key followed by a truncated
/// value is redacted to the end of the fragment rather than trusted. Only a
/// code-shaped value under a classification key keeps its string, because any
/// other string in an upstream echo may be a prompt, message or credential.
/// Numbers and booleans are kept (status codes, counts, retry flags) and nested
/// structures are recursed so their keys stay visible. Quoted strings without a
/// key are dropped once the fragment looks like structure; earlier quoted names
/// in prose survive. Bracket counting is deliberately conservative: prose that
/// merely contains `[` may over-redact later quoted text, never under-redact.
fn scrub_json_values(text: &str, depth: usize) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut last = 0;
    let mut index = 0;
    let mut structured = false;
    let mut brackets = 0usize;
    while index < bytes.len() {
        match bytes[index] {
            b'{' | b'[' => {
                brackets += 1;
                index += 1;
                continue;
            }
            b'}' | b']' => {
                brackets = brackets.saturating_sub(1);
                index += 1;
                continue;
            }
            b'"' => {}
            _ => {
                index += 1;
                continue;
            }
        }
        // A quote escaped by a surrounding JSON string is not a key boundary.
        if index > 0 && bytes[index - 1] == b'\\' {
            index += 1;
            continue;
        }
        let Some(key_end) = string_end(bytes, index) else {
            // An unterminated quote inside an established structure could be a
            // truncated value; keep nothing after it rather than guess.
            if structured || brackets > 0 {
                output.push_str(&text[last..index]);
                output.push_str("\"[REDACTED]\"");
                last = bytes.len();
            }
            break;
        };
        let mut colon = key_end;
        while colon < bytes.len() && bytes[colon].is_ascii_whitespace() {
            colon += 1;
        }
        let Ok(key) = serde_json::from_str::<String>(&text[index..key_end]) else {
            index = key_end;
            continue;
        };
        // A string with no key carries unknown content. Prose keeps its quoted
        // names; inside a structure, or once a pair has established structure,
        // every string is untrusted.
        if colon >= bytes.len() || bytes[colon] != b':' {
            if structured || brackets > 0 {
                output.push_str(&text[last..index]);
                output.push_str("\"[REDACTED]\"");
                last = key_end;
            }
            index = key_end;
            continue;
        }
        structured = true;
        let mut value_start = colon + 1;
        while value_start < bytes.len() && bytes[value_start].is_ascii_whitespace() {
            value_start += 1;
        }
        if value_start >= bytes.len() {
            index = key_end;
            continue;
        }
        if sensitive_key(&key) {
            let value_end = value_end(bytes, value_start);
            output.push_str(&text[last..value_start]);
            output.push_str("\"[REDACTED]\"");
            last = value_end;
            index = value_end;
            continue;
        }
        if bytes[value_start] == b'"' {
            match string_end(bytes, value_start) {
                Some(value_end) => {
                    let decoded = serde_json::from_str::<String>(&text[value_start..value_end]);
                    let untrusted = match decoded {
                        // A kept value must be code-shaped and clean even after
                        // inspection: a code can still encode a secret.
                        Ok(decoded) => {
                            !classification_key(&key)
                                || !classification_value(&decoded)
                                || scrub_embedded(&decoded, depth + 1) != decoded
                        }
                        Err(_) => true,
                    };
                    if untrusted {
                        output.push_str(&text[last..value_start]);
                        output.push_str("\"[REDACTED]\"");
                        last = value_end;
                        index = value_end;
                        continue;
                    }
                    index = value_end;
                    continue;
                }
                None => {
                    // Truncated structure: the tail is not safe text.
                    output.push_str(&text[last..value_start]);
                    output.push_str("\"[REDACTED]\"");
                    last = bytes.len();
                    break;
                }
            }
        }
        index = key_end;
    }
    output.push_str(&text[last..]);
    output
}

fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

/// End of a JSON-like value starting at `start`, capped at the fragment end.
fn value_end(bytes: &[u8], start: usize) -> usize {
    match bytes.get(start) {
        Some(b'"') => string_end(bytes, start).unwrap_or(bytes.len()),
        Some(b'{') | Some(b'[') => {
            let mut depth = 0usize;
            let mut index = start;
            while index < bytes.len() {
                match bytes[index] {
                    b'"' => {
                        index = string_end(bytes, index).unwrap_or(bytes.len());
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return index + 1;
                        }
                    }
                    _ => {}
                }
                index += 1;
            }
            bytes.len()
        }
        Some(_) => {
            let mut index = start;
            while index < bytes.len()
                && !matches!(
                    bytes[index],
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'
                )
            {
                index += 1;
            }
            index
        }
        None => start,
    }
}

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// Redact unquoted credential echoes such as `apiKey=sk-...` or
/// `Authorization: Bearer ...`, keeping the label so the cause stays locatable.
fn scrub_assignments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut last = 0;
    let mut index = 0;
    while index < bytes.len() {
        if !identifier_byte(bytes[index]) {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index;
        while end < bytes.len() && identifier_byte(bytes[end]) {
            end += 1;
        }
        let name = &text[start..end];
        let content = content_key(name);
        if sensitive_key(name) || content {
            let header = header_key(name);
            if let Some(separator) = assignment_separator(bytes, end, header, content) {
                let mut value_start = separator + 1;
                while value_start < bytes.len() && bytes[value_start] == b' ' {
                    value_start += 1;
                }
                if let Some(value_end) = assignment_value_end(bytes, value_start, content, header)
                    && value_end > value_start
                {
                    output.push_str(&text[last..value_start]);
                    output.push_str("[REDACTED]");
                    last = value_end;
                    index = value_end;
                    continue;
                }
            }
        }
        index = end;
    }
    output.push_str(&text[last..]);
    output
}

/// Accept `Name=value` everywhere, and `Name: value` only where a colon cannot
/// be prose: credential headers (`Authorization: ...`) and content keys whose
/// value opens a structured body. That keeps causes such as
/// `Invalid tool arguments: expected object` readable.
fn assignment_separator(
    bytes: &[u8],
    after_name: usize,
    header: bool,
    content: bool,
) -> Option<usize> {
    let mut index = after_name;
    while index < bytes.len() && bytes[index] == b' ' {
        index += 1;
    }
    match bytes.get(index) {
        Some(b'=') => Some(index),
        Some(b':') if header || content => {
            let mut value = index + 1;
            while value < bytes.len() && bytes[value] == b' ' {
                value += 1;
            }
            let opens_body = matches!(bytes.get(value), Some(b'{') | Some(b'[') | Some(b'"'));
            (header || opens_body).then_some(index)
        }
        _ => None,
    }
}

fn assignment_value_end(bytes: &[u8], start: usize, content: bool, header: bool) -> Option<usize> {
    if start >= bytes.len() {
        return None;
    }
    let mut value_start = start;
    if header {
        for scheme in [b"bearer".as_slice(), b"basic".as_slice()] {
            let scheme_end = value_start + scheme.len();
            if scheme_end < bytes.len()
                && bytes[value_start..scheme_end].eq_ignore_ascii_case(scheme)
                && bytes[scheme_end] == b' '
            {
                value_start = scheme_end;
                while value_start < bytes.len() && bytes[value_start] == b' ' {
                    value_start += 1;
                }
                break;
            }
        }
    }
    match bytes.get(value_start) {
        Some(b'"') | Some(b'\'') => {
            let quote = bytes[value_start];
            let mut index = value_start + 1;
            while index < bytes.len() {
                match bytes[index] {
                    b'\\' => index += 2,
                    byte if byte == quote => return Some(index + 1),
                    _ => index += 1,
                }
            }
            Some(bytes.len())
        }
        Some(_) => {
            let mut index = value_start;
            while index < bytes.len() && !assignment_delimiter(bytes[index], content) {
                index += 1;
            }
            (index > start).then_some(index)
        }
        None => None,
    }
}

fn assignment_delimiter(byte: u8, content: bool) -> bool {
    match byte {
        b'"' | b'\'' | b'\r' | b'\n' | b';' | b',' | b'}' | b']' | b')' | b'&' => true,
        b' ' | b'\t' => !content,
        _ => false,
    }
}

/// Bound nesting and payload size before serialization; redact keys as well as known values.
pub(super) fn sanitize(value: Value, secrets: &[String], depth: usize) -> Value {
    if depth > 8 {
        return json!("[depth limit]");
    }
    match value {
        Value::String(text) => Value::String(sanitize_text(&text, secrets)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .take(64)
                .map(|value| sanitize(value, secrets, depth + 1))
                .collect(),
        ),
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .take(64)
                .map(|(key, value)| {
                    let value = if sensitive_key(&key) {
                        json!("[REDACTED]")
                    } else {
                        sanitize(value, secrets, depth + 1)
                    };
                    (key, value)
                })
                .collect(),
        ),
        value => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = concat!(
        "Rig model request failed (provider_response, status=Some(400))\n",
        r#"{"error":{"message":"invalid request","type":"invalid_request_error","#,
        r#""code":"bad_prompt","prompt":"private question","#,
        r#""messages":[{"role":"user","content":"private question"}],"#,
        r#""authorization":"Bearer private-credential","body":"raw payload"}}"#,
    );

    #[test]
    fn embedded_provider_bodies_lose_content_but_keep_classification() {
        let text = sanitize_text(BODY, &[]);
        for secret in [
            "private question",
            "private-credential",
            "raw payload",
            "user",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        for diagnostic in [
            "Rig model request failed (provider_response, status=Some(400))",
            r#""type":"invalid_request_error""#,
            r#""code":"bad_prompt""#,
            r#""error""#,
        ] {
            assert!(text.contains(diagnostic), "{diagnostic} lost: {text}");
        }
    }

    #[test]
    fn embedded_free_text_is_bounded_even_without_a_sensitive_key() {
        // A provider can echo a body under `message`/`detail`/`request`. Short
        // classifications stay; long payloads and nested structures do not.
        let long = json!({"detail": "α".repeat(600)}).to_string();
        let text = sanitize_text(&long, &[]);
        assert!(!text.contains(&"α".repeat(64)), "{text}");
        assert!(text.contains(r#""detail""#), "{text}");
        let nested = json!({"message": json!({"prompt": "private"}).to_string()}).to_string();
        let text = sanitize_text(&nested, &[]);
        assert!(!text.contains("private"), "{text}");
        // A raw request echo is dropped as a whole value.
        let echo = r#"upstream: {"model":"m","request":{"messages":[{"content":"private"}]}}"#;
        let text = sanitize_text(echo, &[]);
        assert!(!text.contains("private"), "{text}");
        assert!(text.contains(r#""model":"m""#), "{text}");
    }

    #[test]
    fn cause_chains_and_unlabeled_text_keep_their_diagnostic_value() {
        let cause = std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "Connection reset by peer",
        );
        let error = anyhow::Error::new(cause)
            .context("Failed to read model response body")
            .context("Invalid model event stream");
        assert_eq!(
            sanitize_text(&format!("{error:#}"), &[]),
            "Invalid model event stream: Failed to read model response body: Connection reset by peer"
        );
        // Prose is not a quoted assignment: the classification stays readable.
        assert_eq!(
            sanitize_text("Provider token: expired; retry later", &[]),
            "Provider token: expired; retry later"
        );
        assert_eq!(
            sanitize_text("Permission confirmation timed out", &[]),
            "Permission confirmation timed out"
        );
    }

    #[test]
    fn unquoted_credential_echoes_are_redacted_but_labels_remain() {
        let text = sanitize_text(
            "request failed: apiKey=sk-private Authorization: Bearer token-value command=rm -rf /tmp; done",
            &[],
        );
        for secret in ["sk-private", "token-value", "rm -rf /tmp"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        for label in ["apiKey=", "Authorization:", "command=", "done"] {
            assert!(text.contains(label), "{label} lost: {text}");
        }
        assert_eq!(
            sanitize_text(r#"url?api_key=private&page=2"#, &[]),
            "url?api_key=[REDACTED]&page=2"
        );
    }

    #[test]
    fn truncated_or_escaped_echoes_are_not_treated_as_plain_text() {
        // A body cut off mid-value must not leak the remaining tail.
        let truncated = sanitize_text(r#"error: {"prompt": "priv"#, &[]);
        assert!(!truncated.contains("priv"), "{truncated}");
        // A JSON string that itself contains an encoded body is redacted whole.
        let escaped = r#"provider said: {"detail":"{\"prompt\":\"private input\"}"}"#;
        let text = sanitize_text(escaped, &[]);
        assert!(!text.contains("private input"), "{text}");
        // Long unknown free text inside an echo is payload, not classification.
        let long = json!({"error": {"message": "x".repeat(600)}}).to_string();
        let text = sanitize_text(&long, &[]);
        assert!(!text.contains(&"x".repeat(64)), "{text}");
        assert!(text.contains(r#""error""#), "{text}");
        // Depth and size limits keep adversarial nesting bounded.
        let mut nested = String::from("private payload");
        for _ in 0..6 {
            nested = json!({"n": nested}).to_string();
        }
        let text = sanitize_text(&nested, &[]);
        assert!(!text.contains("private payload"), "{text}");
        let text = sanitize_text(&"α".repeat(100_000), &[]);
        assert_eq!(text.chars().count(), MAX_DIAGNOSTIC_CHARS);
    }

    #[test]
    fn known_secrets_still_win_and_unicode_limits_hold() {
        let text = sanitize_text("failed with sk-known-token", &["sk-known-token".into()]);
        assert_eq!(text, "failed with [REDACTED]");
        let text = sanitize_text(&"β".repeat(5000), &[]);
        assert_eq!(text.chars().count(), MAX_DIAGNOSTIC_CHARS);
        assert!(text.chars().all(|character| character == 'β'));
    }

    #[test]
    fn prose_causes_survive_even_when_they_contain_key_like_words() {
        // A colon after a non-header, non-payload word is prose, not an echo.
        for cause in [
            "Invalid tool arguments: expected object",
            "Permission targets kept changing; try again",
            "MCP OAuth: run sparrow mcp login <server>",
            "Invalid model event stream: Failed to read model response body: Connection reset by peer",
            "Model generation failed: Cannot save session: disk full",
            "Tool `read` failed: ENOENT: no such file or directory",
            "Conflict with 3 uncommitted changes (dirty worktree)",
            "http error: status=429 retry-after=30",
        ] {
            assert_eq!(sanitize_text(cause, &[]), cause);
        }
        // Ordinary header names are not credentials.
        assert_eq!(
            sanitize_text("Content-Type: application/json", &[]),
            "Content-Type: application/json"
        );
    }

    #[test]
    fn bare_strings_inside_structures_are_redacted_not_leaked() {
        let text = sanitize_text(r#"error {"messages": ["private body"]}"#, &[]);
        assert!(!text.contains("private body"), "{text}");
        // Array entries echoed without a key are dropped too.
        let text = sanitize_text(r#"[ "private entry" ]"#, &[]);
        assert!(!text.contains("private entry"), "{text}");
    }

    #[test]
    fn filters_nested_keys_and_bounds_unicode_strings_arrays_and_depth() {
        let value = sanitize(
            json!({
                "nested": {"access_token": "private", "text": "key"},
                "long": "α".repeat(5000), "array": vec![true; 100],
            }),
            &["key".into()],
            0,
        );
        assert_eq!(value["nested"]["access_token"], "[REDACTED]");
        assert_eq!(value["nested"]["text"], "[REDACTED]");
        assert_eq!(value["long"].as_str().unwrap().chars().count(), 4096);
        assert_eq!(value["array"].as_array().unwrap().len(), 64);
        assert_eq!(sanitize(json!(true), &[], 9), json!("[depth limit]"));
    }

    #[test]
    fn structured_errors_keep_safe_context_and_drop_echoed_bodies() {
        let value = sanitize(
            json!({
                "sessionId": "session-1",
                "attempt": 2,
                "error": BODY,
                "reason": "providerError",
            }),
            &[],
            0,
        );
        assert_eq!(value["sessionId"], "session-1");
        assert_eq!(value["attempt"], 2);
        assert_eq!(value["reason"], "providerError");
        let error = value["error"].as_str().unwrap();
        assert!(!error.contains("private question"), "{error}");
        assert!(
            error.contains("Rig model request failed (provider_response"),
            "{error}"
        );
    }
}
