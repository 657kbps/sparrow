use serde_json::{Value, json};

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

fn sensitive_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['_', '-'], "");
    SENSITIVE_KEYS.contains(&normalized.as_str())
        || ["apikey", "token", "password", "secret"]
            .iter()
            .any(|suffix| normalized.ends_with(suffix))
}

pub(super) fn redact_text(text: &str, secrets: &[String]) -> String {
    secrets.iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, "[REDACTED]")
    })
}

/// Bound nesting and payload size before serialization; redact keys as well as known values.
pub(super) fn sanitize(value: Value, secrets: &[String], depth: usize) -> Value {
    if depth > 8 {
        return json!("[depth limit]");
    }
    match value {
        Value::String(text) => {
            Value::String(redact_text(&text, secrets).chars().take(4096).collect())
        }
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
}
