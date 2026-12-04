//! Strict recursive JSON Schema validator for [`superapp_core::AppActionSpec::input_schema_json`].
//!
//! Validates model-supplied arguments before any agent tool runs, returning concise actionable
//! error messages (e.g. `missing required field 'thread_ids'`, `unknown field 'foo'`) that
//! Claude can self-correct on.

use serde_json::Value;

/// Validates `input` against the JSON Schema parsed from `schema_json`.
pub fn validate_json_schema(schema_json: &str, input: &Value) -> Result<(), String> {
    let schema: Value = serde_json::from_str(schema_json)
        .map_err(|e| format!("internal error: invalid action JSON Schema: {e}"))?;
    validate_node(&schema, input, "")
}

fn validate_node(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let field_label = if path.is_empty() { "input" } else { path };

    // 1. `type` check (single string or union array of type names).
    if let Some(ty) = schema.get("type") {
        let ok = match ty {
            Value::String(expected) => matches_type(expected, value),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|expected| matches_type(expected, value)),
            _ => true,
        };
        if !ok {
            return Err(format!(
                "`{field_label}` must match type {ty}, got {}",
                json_kind(value)
            ));
        }
    }

    // 2. `enum` check.
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|a| a == value)
    {
        return Err(format!(
            "`{field_label}` must be one of {:?}",
            allowed
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
        ));
    }

    // 3. Object checks (`required`, `properties`, `additionalProperties: false`).
    if let Value::Object(map) = value {
        if let Some(Value::Array(req)) = schema.get("required") {
            for r in req.iter().filter_map(Value::as_str) {
                if !map.contains_key(r) {
                    let full = join_path(path, r);
                    return Err(format!("missing required field `{full}`"));
                }
            }
        }
        let props = schema.get("properties").and_then(Value::as_object);
        let disallow_extra = schema
            .get("additionalProperties")
            .and_then(Value::as_bool)
            == Some(false);
        for (k, v) in map {
            let child_path = join_path(path, k);
            if let Some(p_schema) = props.and_then(|p| p.get(k)) {
                validate_node(p_schema, v, &child_path)?;
            } else if disallow_extra {
                return Err(format!("unknown field `{child_path}`"));
            }
        }
    }

    // 4. Array checks (`minItems`, `items`).
    if let Value::Array(items) = value {
        if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64)
            && (items.len() as u64) < min_items
        {
            return Err(format!(
                "`{field_label}` must contain at least {min_items} item(s)"
            ));
        }
        if let Some(item_schema) = schema.get("items") {
            for (idx, item) in items.iter().enumerate() {
                let item_path = format!("{field_label}[{idx}]");
                validate_node(item_schema, item, &item_path)?;
            }
        }
    }

    Ok(())
}

fn matches_type(expected: &str, value: &Value) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "integer" => value
            .as_i64()
            .is_some()
            || value.as_u64().is_some()
            || value
                .as_f64()
                .is_some_and(|f| f.is_finite() && f.fract() == 0.0),
        "number" => value.is_number(),
        _ => true,
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn join_path(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_string()
    } else {
        format!("{parent}.{key}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use superapp_core::default_registry;

    #[test]
    fn all_registered_action_schemas_parse_cleanly_and_validate() {
        let reg = default_registry();
        for tbl in reg.all_tables() {
            assert!(
                tbl.columns.len() <= 64,
                "table '{}' has {} columns (> SQLITE_LIMIT_COLUMN=64 in open_ro/execute_readonly_on_conn)",
                tbl.name,
                tbl.columns.len()
            );
        }
        for act in reg.actions() {
            let parsed: Value = serde_json::from_str(act.input_schema_json)
                .unwrap_or_else(|e| panic!("invalid JSON schema on '{}': {e}", act.name));
            assert_eq!(parsed.get("type").and_then(Value::as_str), Some("object"));
        }

        let archive = reg.action("mail.archive").unwrap();
        assert!(validate_json_schema(
            archive.input_schema_json,
            &json!({"thread_ids": ["t1", "t2"]})
        )
        .is_ok());
        assert!(validate_json_schema(archive.input_schema_json, &json!({})).is_err());
        assert!(validate_json_schema(archive.input_schema_json, &json!({"thread_ids": []})).is_err());
        assert!(validate_json_schema(
            archive.input_schema_json,
            &json!({"thread_ids": ["t1"], "extra": 1})
        )
        .is_err());

        let open = reg.action("panels.open").unwrap();
        assert!(validate_json_schema(
            open.input_schema_json,
            &json!({"kind": "mail.thread", "arg": "t1", "placement": "sidebar"})
        )
        .is_ok());
        assert!(validate_json_schema(
            open.input_schema_json,
            &json!({"kind": "mail.thread", "placement": "invalid_zone"})
        )
        .is_err());
    }
}
