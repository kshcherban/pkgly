// ABOUTME: Tolerant parsing for list-valued ID-token claims such as `groups` and `roles`.
// ABOUTME: Providers disagree on the claim shape, so a bad value must never fail a login.
use serde_json::Value;
use tracing::{debug, warn};

/// Normalize verified claims after selecting the provider's delimiter policy.
/// Never log group or role names.
pub(super) fn lenient_string_list(
    claim: &'static str,
    value: Option<&Value>,
    split: bool,
) -> Option<Vec<String>> {
    match value? {
        Value::Null => None,
        Value::Array(items) => Some(strings_from_array(claim, items)),
        Value::String(text) => Some(strings_from_text(claim, text, split)),
        other => {
            warn!(
                claim,
                kind = value_kind(other),
                "Ignoring claim with unsupported type"
            );
            None
        }
    }
}

fn strings_from_text(claim: &'static str, text: &str, split: bool) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    if text.starts_with('[') {
        return match serde_json::from_str::<Vec<Value>>(text) {
            Ok(items) => strings_from_array(claim, &items),
            Err(_) => vec![text.to_owned()],
        };
    }
    // JSON-like objects and quoted strings can also contain literal commas.
    if !split || text.starts_with(['{', '"']) {
        return vec![text.to_owned()];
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
