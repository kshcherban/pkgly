// ABOUTME: Tolerant deserializers for list-valued ID-token claims such as `groups` and `roles`.
// ABOUTME: Providers disagree on the claim shape, so a bad value must never fail a login.
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use tracing::{debug, warn};

/// Deserialize the `roles` claim with [`lenient_string_list`].
pub(super) fn roles_claim<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    lenient_string_list("roles", deserializer)
}

/// Deserialize the `groups` claim with [`lenient_string_list`].
pub(super) fn groups_claim<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    lenient_string_list("groups", deserializer)
}

/// Read a list-like claim without ever rejecting the token over its shape.
///
/// Accepted shapes:
/// - missing or `null` → `None`
/// - array → its string elements, trimmed, in order; empty and non-string
///   elements are dropped. Elements are never split on commas.
/// - string → a string holding a JSON array (`"[\"a\",\"b\"]"`) is parsed as that
///   array; any other string is split on commas. Entries are trimmed and empty
///   entries dropped. Whitespace is not a separator, so `"Engineering Team"`
///   stays one group.
/// - anything else (number, bool, object) → `None`, logged at warn level.
///
/// Values are never logged because group names can be sensitive.
pub(super) fn lenient_string_list<'de, D>(
    claim: &'static str,
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Null => None,
        Value::Array(items) => Some(strings_from_array(claim, &items)),
        Value::String(text) => Some(strings_from_text(claim, &text)),
        other => {
            warn!(
                claim,
                kind = value_kind(&other),
                "Ignoring claim with unsupported type"
            );
            None
        }
    })
}

fn strings_from_text(claim: &'static str, text: &str) -> Vec<String> {
    let text = text.trim();
    if text.starts_with('[') {
        match serde_json::from_str::<Vec<Value>>(text) {
            Ok(items) => return strings_from_array(claim, &items),
            Err(_) => debug!(
                claim,
                "Claim looks like a JSON array but is not; splitting on commas"
            ),
        }
    }
    text.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

fn strings_from_array(claim: &'static str, items: &[Value]) -> Vec<String> {
    let mut ignored = 0usize;
    let collected = items
        .iter()
        .filter_map(|item| match item.as_str() {
            Some(text) => Some(text.trim()).filter(|text| !text.is_empty()),
            None => {
                ignored += 1;
                None
            }
        })
        .map(str::to_owned)
        .collect();
    if ignored > 0 {
        debug!(claim, ignored, "Ignored non-string elements in claim list");
    }
    collected
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests;
