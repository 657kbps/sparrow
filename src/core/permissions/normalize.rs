//! Flat-config normalization: turn the `permission` document into a flat
//! `Ruleset`, expanding the bare `path` / `external` sugar keys into
//! their directional members.

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::rule::{Layer, Rule, Ruleset, State};
use super::surfaces::family_members;

/// The universal fallback when `permission["*"]` is absent.
pub const DEFAULT_UNIVERSAL_FALLBACK: State = State::Ask;

/// Validate a permission document, rejecting anything a rule cannot be built
/// from rather than silently dropping it.
pub fn validate(policy: &Value) -> Result<()> {
    let object = policy.as_object().context("Permission must be an object")?;
    for (surface, entries) in object {
        if let Some(state) = entries.as_str() {
            ensure!(
                State::parse(state).is_some(),
                "Invalid permission action for {surface}"
            );
            continue;
        }
        ensure!(surface != "*", "Permission fallback must be an action");
        for (pattern, entry) in entries
            .as_object()
            .with_context(|| format!("Invalid permission rules for {surface}"))?
        {
            if let Some(state) = entry.as_str() {
                ensure!(
                    State::parse(state).is_some(),
                    "Invalid permission action for {surface}: {pattern}"
                );
                continue;
            }
            ensure!(
                entry["action"] == "deny"
                    && entry
                        .as_object()
                        .is_some_and(|o| o.keys().all(|k| k == "action" || k == "reason"))
                    && entry.get("reason").is_none_or(Value::is_string),
                "Invalid permission denial for {surface}: {pattern}"
            );
        }
    }
    Ok(())
}

/// The universal fallback the document declares, or `ask` when it declares none.
pub fn universal_fallback(policy: &Value) -> State {
    policy["*"]
        .as_str()
        .and_then(State::parse)
        .unwrap_or(DEFAULT_UNIVERSAL_FALLBACK)
}

/// Build the config-layer rules from a permission document.
///
/// The universal `"*"` key feeds the synthesized default only and produces no
/// config rule, so an unknown tool still resolves through the default layer
/// rather than through a pattern that happens to match it.
pub fn rules_from_config(policy: &Value) -> Result<Ruleset> {
    let Some(object) = policy.as_object() else {
        return Ok(Vec::new());
    };
    let mut rules = Vec::new();
    for (surface, entries) in expand_directional_sugar(object) {
        if surface == "*" {
            continue;
        }
        push_entries(&mut rules, &surface, &entries);
    }
    Ok(rules)
}

/// Rewrite one scope's flat permission object so the bare `path` and
/// `external` sugar keys are replaced by their directional members.
///
/// The intra-surface merge order is normative: sugar-derived entries come first
/// and explicit directional entries append after them, whatever the keys'
/// textual order, so a config and its key-order-swapped twin mean the same
/// thing. A pattern the explicit entry redefines is emitted once, at the
/// explicit entry's position, so last-match-wins gives it the final say.
fn expand_directional_sugar(object: &serde_json::Map<String, Value>) -> Vec<(String, Value)> {
    fn assign(expanded: &mut Vec<(String, Value)>, surface: String, value: Value) {
        if let Some(slot) = expanded.iter_mut().find(|(name, _)| *name == surface) {
            slot.1 = value;
        } else {
            expanded.push((surface, value));
        }
    }
    let mut expanded: Vec<(String, Value)> = Vec::new();
    for (surface, value) in object {
        let Some((read, write)) = family_members(surface) else {
            if !expanded.iter().any(|(name, _)| name == surface) {
                expanded.push((surface.clone(), value.clone()));
            }
            continue;
        };
        for member in [read, write] {
            let merged = append_explicit_entries(value, object.get(&member));
            assign(&mut expanded, member, merged);
        }
    }
    expanded
}

/// The sugar-derived entries followed by the explicit directional entries.
fn append_explicit_entries(sugar: &Value, explicit: Option<&Value>) -> Value {
    let sugar = to_pattern_map(sugar);
    let Some(explicit) = explicit else {
        return Value::Object(sugar);
    };
    let explicit = to_pattern_map(explicit);
    let mut merged = explicit.clone();
    for (pattern, action) in sugar {
        if !explicit.contains_key(&pattern) {
            merged.insert(pattern, action);
        }
    }
    // Re-key so the sugar entries lead and the explicit entries keep the last
    // word: serde_json's preserve_order map keeps insertion order, and the
    // explicit entries were inserted first above as a cheap membership set.
    let mut ordered = serde_json::Map::new();
    for (pattern, action) in &merged {
        if !explicit.contains_key(pattern) {
            ordered.insert(pattern.clone(), action.clone());
        }
    }
    for (pattern, action) in explicit {
        ordered.insert(pattern, action);
    }
    Value::Object(ordered)
}

/// A catch-all string is shorthand for `{ "*": action }`.
fn to_pattern_map(value: &Value) -> serde_json::Map<String, Value> {
    match value {
        Value::String(state) => {
            let mut map = serde_json::Map::new();
            map.insert("*".to_string(), Value::String(state.clone()));
            map
        }
        Value::Object(map) => map.clone(),
        other => {
            let mut map = serde_json::Map::new();
            map.insert("*".to_string(), other.clone());
            map
        }
    }
}

fn push_entries(rules: &mut Ruleset, surface: &str, entries: &Value) {
    match entries {
        Value::String(state) => {
            if let Some(state) = State::parse(state) {
                rules.push(Rule::new(surface, "*", state).layer(Layer::Config));
            }
        }
        Value::Object(map) => {
            for (pattern, entry) in map {
                if let Some(state) = entry.as_str().and_then(State::parse) {
                    rules.push(Rule::new(surface, pattern, state).layer(Layer::Config));
                    continue;
                }
                if entry["action"] == "deny" {
                    rules.push(Rule {
                        surface: surface.to_string(),
                        pattern: pattern.clone(),
                        state: State::Deny,
                        reason: entry["reason"].as_str().map(String::from),
                        layer: Layer::Config,
                        literal_path: false,
                        literal_command: false,
                        directory_path: false,
                    });
                }
            }
        }
        _ => {}
    }
}

/// Synthesize the universal catch-all and compose it with the config rules.
///
/// Priority is array order: the default sits at index 0, so every config rule
/// overrides it through last-match-wins.
pub fn compose(universal: State, config: Ruleset) -> Ruleset {
    let mut rules = vec![Rule {
        surface: "*".to_string(),
        pattern: "*".to_string(),
        state: universal,
        reason: None,
        layer: Layer::Default,
        literal_path: false,
        literal_command: false,
        directory_path: false,
    }];
    rules.extend(config);
    rules
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn directional_sugar_expands_and_explicit_entries_win() {
        let policy = json!({
            "path": {"*": "allow", "*.env": "deny"},
            "path_write": {"*.env": "ask"}
        });
        let rules = rules_from_config(&policy).unwrap();
        let surfaces: Vec<&str> = rules.iter().map(|rule| rule.surface.as_str()).collect();
        assert_eq!(
            surfaces,
            vec!["path_read", "path_read", "path_write", "path_write"]
        );
        // `*.env` on path_write is redefined once, at the explicit position.
        let write_env: Vec<State> = rules
            .iter()
            .filter(|rule| rule.surface == "path_write" && rule.pattern == "*.env")
            .map(|rule| rule.state)
            .collect();
        assert_eq!(write_env, vec![State::Ask]);
        let read_env = rules
            .iter()
            .find(|rule| rule.surface == "path_read" && rule.pattern == "*.env")
            .unwrap();
        assert_eq!(read_env.state, State::Deny);
    }

    #[test]
    fn external_sugar_expands_to_external_read_and_external_write() {
        let policy = json!({
            "external": "ask",
            "external_read": {
                "~/Documents/reference/*": "allow"
            },
            "external_write": {
                "~/.ssh/*": "deny"
            }
        });
        let rules = rules_from_config(&policy).unwrap();
        let read_rules: Vec<_> = rules
            .iter()
            .filter(|r| r.surface == "external_read")
            .collect();
        assert_eq!(read_rules.len(), 2);
        assert_eq!(read_rules[0].pattern, "*");
        assert_eq!(read_rules[0].state, State::Ask);
        assert_eq!(read_rules[1].pattern, "~/Documents/reference/*");
        assert_eq!(read_rules[1].state, State::Allow);

        let write_rules: Vec<_> = rules
            .iter()
            .filter(|r| r.surface == "external_write")
            .collect();
        assert_eq!(write_rules.len(), 2);
        assert_eq!(write_rules[0].pattern, "*");
        assert_eq!(write_rules[0].state, State::Ask);
        assert_eq!(write_rules[1].pattern, "~/.ssh/*");
        assert_eq!(write_rules[1].state, State::Deny);
    }

    #[test]
    fn legacy_external_directory_sugar_expands_to_external_read_and_external_write() {
        let policy = json!({
            "external_directory": "ask",
            "external_read": {
                "~/Documents/reference/*": "allow"
            },
            "external_write": {
                "~/.ssh/*": "deny"
            }
        });
        let rules = rules_from_config(&policy).unwrap();
        let read_rules: Vec<_> = rules
            .iter()
            .filter(|r| r.surface == "external_read")
            .collect();
        assert_eq!(read_rules.len(), 2);
        assert_eq!(read_rules[0].pattern, "*");
        assert_eq!(read_rules[0].state, State::Ask);
        assert_eq!(read_rules[1].pattern, "~/Documents/reference/*");
        assert_eq!(read_rules[1].state, State::Allow);

        let write_rules: Vec<_> = rules
            .iter()
            .filter(|r| r.surface == "external_write")
            .collect();
        assert_eq!(write_rules.len(), 2);
        assert_eq!(write_rules[0].pattern, "*");
        assert_eq!(write_rules[0].state, State::Ask);
        assert_eq!(write_rules[1].pattern, "~/.ssh/*");
        assert_eq!(write_rules[1].state, State::Deny);
    }

    #[test]
    fn invalid_documents_are_rejected() {
        assert!(validate(&json!({"*": "maybe"})).is_err());
        assert!(validate(&json!({"*": {}})).is_err());
        assert!(validate(&json!({"bash": "nope"})).is_err());
        assert!(validate(&json!({"bash": {"rm *": {"action": "ask"}}})).is_err());
        assert!(validate(&json!({"bash": {"rm *": {"action": "deny", "reason": "no"}}})).is_ok());
    }

    #[test]
    fn compose_puts_the_default_first() {
        let rules = compose(
            State::Ask,
            rules_from_config(&json!({"bash": "allow"})).unwrap(),
        );
        assert_eq!(rules[0].layer, Layer::Default);
        assert_eq!(rules[0].surface, "*");
        assert_eq!(rules[1].surface, "bash");
    }
}
