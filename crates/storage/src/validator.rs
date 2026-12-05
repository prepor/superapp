//! Strict recursive JSON Schema validator for [`superapp_core::AppActionSpec::input_schema_json`]
//! and custom-panel structured AI outputs.
//!
//! Security & correctness invariants:
//! - Enforces all supported JSON Schema Draft 2020-12 / Draft-07 keywords (`type`, `enum`,
//!   `const`, `required`, `properties`, `additionalProperties`, `minProperties`, `maxProperties`,
//!   `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`, `minLength`,
//!   `maxLength`, `minItems`, `maxItems`, `uniqueItems`, `items`, `prefixItems`, `anyOf`, `oneOf`,
//!   `allOf`, `not`, local `$ref` into `$defs`/`definitions`).
//! - Rejects unsupported constraint keywords (`pattern`, `format`, `if`/`then`/`else`,
//!   `patternProperties`, remote `$ref`), cyclic `$ref` chains, and exponential `$ref` DAG blowups
//!   up front in [`validate_supported_json_schema`].
//! - Bounds runtime validation strictly with a shared total step budget (`MAX_VALIDATION_STEPS`),
//!   propagating budget/depth exhaustion as fatal errors through `anyOf`/`oneOf`/`not`.
//! - Uses exact integer (`i128`) and decimal-mantissa arithmetic for `multipleOf`, bounds, and
//!   numeric equality (`const`/`enum`/`uniqueItems`) so large integers (> 2^53) and decimals never
//!   suffer floating-point drift.

use std::cmp::Ordering;
use std::collections::HashSet;

use serde_json::{Number, Value};

const MAX_SCHEMA_DEPTH: usize = 32;
const MAX_SCHEMA_EXPANDED_NODES: usize = 4_096;
const MAX_VALIDATION_STEPS: usize = 10_000;

const SUPPORTED_SCHEMA_KEYS: &[&str] = &[
    // Structural / validation keywords enforced by `validate_node`
    "type",
    "enum",
    "const",
    "required",
    "properties",
    "additionalProperties",
    "minProperties",
    "maxProperties",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "uniqueItems",
    "items",
    "prefixItems",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "$ref",
    // Definition containers & metadata annotations (non-constraining)
    "$defs",
    "definitions",
    "$schema",
    "$id",
    "$comment",
    "title",
    "description",
    "default",
    "examples",
    "readOnly",
    "writeOnly",
    "deprecated",
];

enum ValidationErr {
    /// Normal schema constraint mismatch (may be handled by `anyOf` / `oneOf` / `not`).
    Mismatch(String),
    /// Unrecoverable structural/budget/recursion failure (NEVER masked by `anyOf` / `oneOf` / `not`).
    Fatal(String),
}

impl ValidationErr {
    fn into_message(self) -> String {
        match self {
            Self::Mismatch(m) | Self::Fatal(m) => m,
        }
    }
}

/// Verifies that `schema` is a well-formed JSON Schema object using only keywords strictly
/// enforced by [`validate_json_schema`], with acyclic local `$ref`s and bounded expanded size
/// (rejecting cyclic `$ref`s and exponential DAG diamonds up front before calling an external API).
pub fn validate_supported_json_schema(schema: &Value) -> Result<(), String> {
    if !schema.is_object() {
        return Err("JSON Schema root must be a JSON object".into());
    }
    let mut visiting = HashSet::<String>::new();
    let mut budget = MAX_SCHEMA_EXPANDED_NODES;
    check_supported_node(schema, schema, "", 0, &mut visiting, &mut budget)
}

fn check_supported_node(
    root: &Value,
    node: &Value,
    path: &str,
    depth: usize,
    visiting: &mut HashSet<String>,
    budget: &mut usize,
) -> Result<(), String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(format!(
            "JSON Schema exceeds maximum nesting depth ({MAX_SCHEMA_DEPTH})"
        ));
    }
    if *budget == 0 {
        return Err(format!(
            "JSON Schema exceeds maximum expanded complexity budget ({MAX_SCHEMA_EXPANDED_NODES} nodes)"
        ));
    }
    *budget -= 1;

    let label = if path.is_empty() { "$" } else { path };
    let Some(obj) = node.as_object() else {
        return Err(format!("JSON Schema at `{label}` must be an object"));
    };

    for (k, v) in obj {
        if !SUPPORTED_SCHEMA_KEYS.contains(&k.as_str()) {
            return Err(format!(
                "Unsupported JSON Schema keyword `{k}` at `{label}` (supported validation keywords: type, enum, const, required, properties, additionalProperties, minProperties, maxProperties, minimum, maximum, exclusiveMinimum, exclusiveMaximum, multipleOf, minLength, maxLength, minItems, maxItems, uniqueItems, items, prefixItems, anyOf, oneOf, allOf, not, local $ref)"
            ));
        }
        match k.as_str() {
            "type" => match v {
                Value::String(s) => check_type_name(s, label)?,
                Value::Array(arr) if !arr.is_empty() => {
                    for item in arr {
                        let Some(s) = item.as_str() else {
                            return Err(format!(
                                "`type` array entries at `{label}` must be strings"
                            ));
                        };
                        check_type_name(s, label)?;
                    }
                }
                _ => {
                    return Err(format!(
                        "`type` at `{label}` must be a type name string or non-empty string array"
                    ));
                }
            },
            "enum" => {
                if !v.as_array().is_some_and(|a| !a.is_empty()) {
                    return Err(format!("`enum` at `{label}` must be a non-empty array"));
                }
            }
            "required" => {
                let Some(arr) = v.as_array() else {
                    return Err(format!("`required` at `{label}` must be an array of strings"));
                };
                if !arr.iter().all(Value::is_string) {
                    return Err(format!("`required` at `{label}` must contain only strings"));
                }
            }
            "properties" => {
                let Some(props) = v.as_object() else {
                    return Err(format!("`properties` at `{label}` must be an object"));
                };
                for (prop_name, prop_schema) in props {
                    check_supported_node(
                        root,
                        prop_schema,
                        &join_path(path, prop_name),
                        depth + 1,
                        visiting,
                        budget,
                    )?;
                }
            }
            "additionalProperties" => match v {
                Value::Bool(_) => {}
                Value::Object(_) => {
                    check_supported_node(
                        root,
                        v,
                        &join_path(path, "additionalProperties"),
                        depth + 1,
                        visiting,
                        budget,
                    )?;
                }
                _ => {
                    return Err(format!(
                        "`additionalProperties` at `{label}` must be a boolean or schema object"
                    ));
                }
            },
            "minProperties" | "maxProperties" | "minLength" | "maxLength" | "minItems"
            | "maxItems" => {
                if v.as_u64().is_none() {
                    return Err(format!(
                        "`{k}` at `{label}` must be a non-negative integer"
                    ));
                }
            }
            "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                if !v.as_f64().is_some_and(|f| f.is_finite()) {
                    return Err(format!("`{k}` at `{label}` must be a finite number"));
                }
            }
            "multipleOf" => {
                let ok = v
                    .as_number()
                    .and_then(parse_decimal_exact)
                    .is_some_and(|(m, _)| m > 0);
                if !ok {
                    return Err(format!(
                        "`multipleOf` at `{label}` must be a positive finite number within exact decimal precision"
                    ));
                }
            }
            "uniqueItems" => {
                if !v.is_boolean() {
                    return Err(format!("`uniqueItems` at `{label}` must be a boolean"));
                }
            }
            "items" => {
                check_supported_node(
                    root,
                    v,
                    &join_path(path, "items"),
                    depth + 1,
                    visiting,
                    budget,
                )?;
            }
            "prefixItems" | "anyOf" | "oneOf" | "allOf" => {
                let Some(arr) = v.as_array() else {
                    return Err(format!("`{k}` at `{label}` must be an array of schemas"));
                };
                if arr.is_empty() {
                    return Err(format!("`{k}` at `{label}` must be a non-empty array"));
                }
                for (i, sub) in arr.iter().enumerate() {
                    check_supported_node(
                        root,
                        sub,
                        &format!("{}[{i}]", join_path(path, k)),
                        depth + 1,
                        visiting,
                        budget,
                    )?;
                }
            }
            "not" => {
                check_supported_node(
                    root,
                    v,
                    &join_path(path, "not"),
                    depth + 1,
                    visiting,
                    budget,
                )?;
            }
            "$ref" => {
                let Some(ref_str) = v.as_str() else {
                    return Err(format!("`$ref` at `{label}` must be a string"));
                };
                let target = resolve_local_ref(root, ref_str).ok_or_else(|| {
                    format!(
                        "Unsupported or unresolvable `$ref` `{ref_str}` at `{label}` (only local `#/$defs/...` or `#/definitions/...` references are supported)"
                    )
                })?;
                if !visiting.insert(ref_str.to_string()) {
                    return Err(format!(
                        "Cyclic JSON Schema `$ref` `{ref_str}` at `{label}` is not supported"
                    ));
                }
                let res = check_supported_node(
                    root,
                    target,
                    &format!("{label}->{ref_str}"),
                    depth + 1,
                    visiting,
                    budget,
                );
                visiting.remove(ref_str);
                res?;
            }
            "$defs" | "definitions" => {
                let Some(defs) = v.as_object() else {
                    return Err(format!("`{k}` at `{label}` must be an object"));
                };
                // Validate unused definitions too (using their own definition-level budget check
                // while still catching unsupported keywords and self-cycles inside definitions).
                for (def_name, def_schema) in defs {
                    let def_ref = format!("#/{k}/{def_name}");
                    if !visiting.insert(def_ref.clone()) {
                        return Err(format!(
                            "Cyclic JSON Schema definition `{def_ref}` is not supported"
                        ));
                    }
                    let res = check_supported_node(
                        root,
                        def_schema,
                        &format!("{label}.{k}.{def_name}"),
                        depth + 1,
                        visiting,
                        budget,
                    );
                    visiting.remove(&def_ref);
                    res?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_type_name(name: &str, label: &str) -> Result<(), String> {
    match name {
        "object" | "array" | "string" | "boolean" | "null" | "integer" | "number" => Ok(()),
        other => Err(format!("Unknown JSON Schema type `{other}` at `{label}`")),
    }
}

fn resolve_local_ref<'a>(root: &'a Value, ref_str: &str) -> Option<&'a Value> {
    let pointer = ref_str.strip_prefix('#')?;
    if !(pointer.starts_with("/$defs/") || pointer.starts_with("/definitions/")) {
        return None;
    }
    root.pointer(pointer)
}

/// Validates `input` against the JSON Schema parsed from `schema_json`.
pub fn validate_json_schema(schema_json: &str, input: &Value) -> Result<(), String> {
    let schema: Value = serde_json::from_str(schema_json)
        .map_err(|e| format!("internal error: invalid action JSON Schema: {e}"))?;
    let mut steps = MAX_VALIDATION_STEPS;
    validate_node(&schema, &schema, input, "", 0, &mut steps).map_err(ValidationErr::into_message)
}

fn validate_node(
    root: &Value,
    schema: &Value,
    value: &Value,
    path: &str,
    depth: usize,
    steps: &mut usize,
) -> Result<(), ValidationErr> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(ValidationErr::Fatal(format!(
            "JSON Schema validation exceeded maximum recursion depth ({MAX_SCHEMA_DEPTH})"
        )));
    }
    if *steps == 0 {
        return Err(ValidationErr::Fatal(format!(
            "JSON Schema validation exceeded maximum evaluation step budget ({MAX_VALIDATION_STEPS})"
        )));
    }
    *steps -= 1;

    let field_label = if path.is_empty() { "input" } else { path };

    // 0. Local `$ref` resolution (`#/$defs/...` or `#/definitions/...`).
    if let Some(ref_str) = schema.get("$ref").and_then(Value::as_str) {
        let target = resolve_local_ref(root, ref_str).ok_or_else(|| {
            ValidationErr::Fatal(format!(
                "unresolvable JSON Schema `$ref` `{ref_str}` at `{field_label}`"
            ))
        })?;
        validate_node(root, target, value, path, depth + 1, steps)?;
    }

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
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must match type {ty}, got {}",
                json_kind(value)
            )));
        }
    }

    // 2. `const` and `enum` checks.
    if let Some(expected_const) = schema.get("const")
        && !json_values_equal(expected_const, value)
    {
        return Err(ValidationErr::Mismatch(format!(
            "`{field_label}` must equal {expected_const}, got {value}"
        )));
    }
    if let Some(Value::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|a| json_values_equal(a, value))
    {
        return Err(ValidationErr::Mismatch(format!(
            "`{field_label}` must be one of {:?}",
            allowed
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
        )));
    }

    // 3. Numeric checks (`minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`).
    if let Value::Number(val_num) = value {
        if let Some(Value::Number(min_num)) = schema.get("minimum")
            && cmp_json_numbers(val_num, min_num) == Some(Ordering::Less)
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must be >= {min_num}, got {val_num}"
            )));
        }
        if let Some(Value::Number(max_num)) = schema.get("maximum")
            && cmp_json_numbers(val_num, max_num) == Some(Ordering::Greater)
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must be <= {max_num}, got {val_num}"
            )));
        }
        if let Some(Value::Number(ex_min)) = schema.get("exclusiveMinimum")
            && matches!(
                cmp_json_numbers(val_num, ex_min),
                Some(Ordering::Less | Ordering::Equal)
            )
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must be > {ex_min}, got {val_num}"
            )));
        }
        if let Some(Value::Number(ex_max)) = schema.get("exclusiveMaximum")
            && matches!(
                cmp_json_numbers(val_num, ex_max),
                Some(Ordering::Greater | Ordering::Equal)
            )
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must be < {ex_max}, got {val_num}"
            )));
        }
        if let Some(Value::Number(mult_num)) = schema.get("multipleOf") {
            match check_multiple_of_exact(val_num, mult_num) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(ValidationErr::Mismatch(format!(
                        "`{field_label}` must be a multiple of {mult_num}, got {val_num}"
                    )));
                }
                Err(fatal_msg) => {
                    return Err(ValidationErr::Fatal(format!("`{field_label}` {fatal_msg}")));
                }
            }
        }
    }

    // 4. String checks (`minLength`, `maxLength` in Unicode scalar values per JSON Schema spec).
    if let Some(s) = value.as_str() {
        let char_len = s.chars().count() as u64;
        if let Some(min_len) = schema.get("minLength").and_then(Value::as_u64)
            && char_len < min_len
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` length must be >= {min_len}, got {char_len}"
            )));
        }
        if let Some(max_len) = schema.get("maxLength").and_then(Value::as_u64)
            && char_len > max_len
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` length must be <= {max_len}, got {char_len}"
            )));
        }
    }

    // 5. Object checks (`required`, `minProperties`, `maxProperties`, `properties`, `additionalProperties`).
    if let Value::Object(map) = value {
        let prop_count = map.len() as u64;
        if let Some(min_props) = schema.get("minProperties").and_then(Value::as_u64)
            && prop_count < min_props
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must have at least {min_props} propert(ies), got {prop_count}"
            )));
        }
        if let Some(max_props) = schema.get("maxProperties").and_then(Value::as_u64)
            && prop_count > max_props
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must have at most {max_props} propert(ies), got {prop_count}"
            )));
        }
        if let Some(Value::Array(req)) = schema.get("required") {
            for r in req.iter().filter_map(Value::as_str) {
                if !map.contains_key(r) {
                    let full = join_path(path, r);
                    return Err(ValidationErr::Mismatch(format!(
                        "missing required field `{full}`"
                    )));
                }
            }
        }
        let props = schema.get("properties").and_then(Value::as_object);
        let addl = schema.get("additionalProperties");
        for (k, v) in map {
            let child_path = join_path(path, k);
            if let Some(p_schema) = props.and_then(|p| p.get(k)) {
                validate_node(root, p_schema, v, &child_path, depth + 1, steps)?;
            } else {
                match addl {
                    Some(Value::Bool(false)) => {
                        return Err(ValidationErr::Mismatch(format!(
                            "unknown field `{child_path}`"
                        )));
                    }
                    Some(addl_schema @ Value::Object(_)) => {
                        validate_node(root, addl_schema, v, &child_path, depth + 1, steps)?;
                    }
                    _ => {}
                }
            }
        }
    }

    // 6. Array checks (`minItems`, `maxItems`, `uniqueItems`, `prefixItems`, `items`).
    if let Value::Array(items) = value {
        let len = items.len() as u64;
        if let Some(min_items) = schema.get("minItems").and_then(Value::as_u64)
            && len < min_items
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must contain at least {min_items} item(s)"
            )));
        }
        if let Some(max_items) = schema.get("maxItems").and_then(Value::as_u64)
            && len > max_items
        {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must contain at most {max_items} item(s), got {len}"
            )));
        }
        if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
            for i in 0..items.len() {
                for j in (i + 1)..items.len() {
                    if *steps == 0 {
                        return Err(ValidationErr::Fatal(format!(
                            "JSON Schema validation exceeded maximum evaluation step budget ({MAX_VALIDATION_STEPS})"
                        )));
                    }
                    *steps -= 1;
                    if json_values_equal(&items[i], &items[j]) {
                        return Err(ValidationErr::Mismatch(format!(
                            "`{field_label}` must contain unique items (duplicate at indices {i} and {j})"
                        )));
                    }
                }
            }
        }
        let prefix_len = if let Some(Value::Array(prefix_schemas)) = schema.get("prefixItems") {
            for (idx, (item, sub_schema)) in items.iter().zip(prefix_schemas.iter()).enumerate() {
                let item_path = format!("{field_label}[{idx}]");
                validate_node(root, sub_schema, item, &item_path, depth + 1, steps)?;
            }
            prefix_schemas.len()
        } else {
            0
        };
        if let Some(item_schema) = schema.get("items") {
            for (idx, item) in items.iter().enumerate().skip(prefix_len) {
                let item_path = format!("{field_label}[{idx}]");
                validate_node(root, item_schema, item, &item_path, depth + 1, steps)?;
            }
        }
    }

    // 7. Combinators (`allOf`, `anyOf`, `oneOf`, `not`) — ALWAYS propagate `Fatal` errors!
    if let Some(Value::Array(all_of)) = schema.get("allOf") {
        for sub in all_of {
            validate_node(root, sub, value, path, depth + 1, steps)?;
        }
    }
    if let Some(Value::Array(any_of)) = schema.get("anyOf") {
        let mut last_err = None;
        let mut matched = false;
        for sub in any_of {
            match validate_node(root, sub, value, path, depth + 1, steps) {
                Ok(()) => {
                    matched = true;
                    break;
                }
                Err(ValidationErr::Fatal(f)) => return Err(ValidationErr::Fatal(f)),
                Err(ValidationErr::Mismatch(e)) => {
                    last_err = Some(e);
                }
            }
        }
        if !matched {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` did not match any `anyOf` branch{}",
                last_err.map(|e| format!(" (e.g. {e})")).unwrap_or_default()
            )));
        }
    }
    if let Some(Value::Array(one_of)) = schema.get("oneOf") {
        let mut matches = 0usize;
        for sub in one_of {
            match validate_node(root, sub, value, path, depth + 1, steps) {
                Ok(()) => matches += 1,
                Err(ValidationErr::Fatal(f)) => return Err(ValidationErr::Fatal(f)),
                Err(ValidationErr::Mismatch(_)) => {}
            }
        }
        if matches != 1 {
            return Err(ValidationErr::Mismatch(format!(
                "`{field_label}` must match exactly one `oneOf` branch, matched {matches}"
            )));
        }
    }
    if let Some(not_schema) = schema.get("not") {
        match validate_node(root, not_schema, value, path, depth + 1, steps) {
            Ok(()) => {
                return Err(ValidationErr::Mismatch(format!(
                    "`{field_label}` must NOT match `not` schema"
                )));
            }
            Err(ValidationErr::Fatal(f)) => return Err(ValidationErr::Fatal(f)),
            Err(ValidationErr::Mismatch(_)) => {}
        }
    }

    Ok(())
}

/// Parses a JSON number into an exact `i128` when representable without fractional part.
fn parse_exact_i128(n: &Number) -> Option<i128> {
    if let Some(i) = n.as_i64() {
        return Some(i128::from(i));
    }
    if let Some(u) = n.as_u64() {
        return Some(i128::from(u));
    }
    let (m, s) = parse_decimal_exact(n)?;
    if s == 0 { Some(m) } else { None }
}

/// Parses a JSON number literal (e.g. `1000000001`, `-0.25`, `1.5e-2`, `1.0`) into normalized
/// exact decimal `(mantissa, scale)` where `value = mantissa / 10^scale` (`scale >= 0`, no
/// trailing fractional zeros). Returns `None` if exponent/precision exceeds exact `i128` range.
fn parse_decimal_exact(n: &Number) -> Option<(i128, u32)> {
    let raw = n.to_string();
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let (coeff, exp_val): (&str, i32) = match rest.find(['e', 'E']) {
        Some(idx) => {
            let e = rest[idx + 1..].parse::<i32>().ok()?;
            (&rest[..idx], e)
        }
        None => (rest, 0),
    };
    if !(-30..=30).contains(&exp_val) {
        return None;
    }
    let (int_part, frac_part) = match coeff.split_once('.') {
        Some((a, b)) => (a, b),
        None => (coeff, ""),
    };
    let mut digits = String::with_capacity(int_part.len() + frac_part.len());
    digits.push_str(int_part);
    digits.push_str(frac_part);
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some((0, 0));
    }
    let mut mantissa = trimmed.parse::<i128>().ok()?;
    if neg {
        mantissa = mantissa.checked_neg()?;
    }
    let raw_scale = (frac_part.len() as i32).checked_sub(exp_val)?;
    let (mut m, mut scale) = if raw_scale >= 0 {
        (mantissa, raw_scale as u32)
    } else {
        let pow = (-raw_scale) as u32;
        let factor = 10_i128.checked_pow(pow)?;
        (mantissa.checked_mul(factor)?, 0u32)
    };
    while scale > 0 && m % 10 == 0 {
        m /= 10;
        scale -= 1;
    }
    Some((m, scale))
}

fn align_decimals(a: (i128, u32), b: (i128, u32)) -> Option<(i128, i128)> {
    let max_scale = a.1.max(b.1);
    let fa = 10_i128.checked_pow(max_scale - a.1)?;
    let fb = 10_i128.checked_pow(max_scale - b.1)?;
    Some((a.0.checked_mul(fa)?, b.0.checked_mul(fb)?))
}

fn cmp_json_numbers(a: &Number, b: &Number) -> Option<Ordering> {
    if let (Some(ia), Some(ib)) = (parse_exact_i128(a), parse_exact_i128(b)) {
        return Some(ia.cmp(&ib));
    }
    if let (Some(da), Some(db)) = (parse_decimal_exact(a), parse_decimal_exact(b))
        && let Some((aa, bb)) = align_decimals(da, db)
    {
        return Some(aa.cmp(&bb));
    }
    a.as_f64()?.partial_cmp(&b.as_f64()?)
}

/// Evaluates JSON Schema `multipleOf` with exact `i128` / decimal arithmetic:
/// - `Ok(true)` when mathematically proven to be an exact multiple
/// - `Ok(false)` when mathematically proven NOT to be a multiple (including `0 < |val| < mult`)
/// - `Err(reason)` (`ValidationErr::Fatal`) when exponents exceed exact decimal precision so
///   combinators (`not`, `oneOf`, `anyOf`) can NEVER turn precision exhaustion into false success.
fn check_multiple_of_exact(val: &Number, mult: &Number) -> Result<bool, String> {
    // Exact integer fast path (`i128`).
    if let (Some(iv), Some(im)) = (parse_exact_i128(val), parse_exact_i128(mult)) {
        if im <= 0 {
            return Err(format!("invalid non-positive multipleOf divisor `{mult}`"));
        }
        return Ok(iv % im == 0);
    }
    // Exact decimal path (`mantissa / 10^scale` in `i128`).
    if let (Some(dv), Some(dm)) = (parse_decimal_exact(val), parse_decimal_exact(mult)) {
        if dm.0 <= 0 {
            return Err(format!("invalid non-positive multipleOf divisor `{mult}`"));
        }
        if dv.0 == 0 {
            return Ok(true);
        }
        if let Some((av, am)) = align_decimals(dv, dm) {
            return Ok(av % am == 0);
        }
        // Check mathematically proven `0 < |val| < mult` case even when scales differ widely.
        if let (Some(fv), Some(fm)) = (val.as_f64(), mult.as_f64())
            && fv.is_finite()
            && fm.is_finite()
            && fm > 0.0
            && fv != 0.0
            && fv.abs() < fm
        {
            return Ok(false);
        }
        return Err(format!(
            "exceeds exact decimal precision for multipleOf `{mult}` (got `{val}`)"
        ));
    }
    // Exact zero is a multiple of any positive finite divisor, even if written `-0e-50`.
    if val.as_f64() == Some(0.0) {
        if mult.as_f64().is_some_and(|m| m.is_finite() && m > 0.0) {
            return Ok(true);
        }
        return Err(format!("invalid non-positive multipleOf divisor `{mult}`"));
    }
    // Any finite nonzero number strictly smaller in magnitude than a positive finite `mult`
    // (`0 < |val| < mult`, e.g. `1e-31` for `multipleOf: 1`) is mathematically proven non-multiple.
    if let (Some(fv), Some(fm)) = (val.as_f64(), mult.as_f64())
        && fv.is_finite()
        && fm.is_finite()
        && fm > 0.0
        && fv != 0.0
        && fv.abs() < fm
    {
        return Ok(false);
    }
    Err(format!(
        "exceeds exact decimal precision for multipleOf `{mult}` (got `{val}`)"
    ))
}

/// Exact JSON Schema equality (`1 == 1.0`, `0.10 == 0.1`, while preserving exact integer
/// distinctions above 2^53 such as `9007199254740992 != 9007199254740993`).
fn json_values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => cmp_json_numbers(na, nb) == Some(Ordering::Equal),
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len() && aa.iter().zip(ab.iter()).all(|(x, y)| json_values_equal(x, y))
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, va)| ob.get(k).is_some_and(|vb| json_values_equal(va, vb)))
        }
        _ => a == b,
    }
}

fn matches_type(expected: &str, value: &Value) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "integer" => {
            value.as_i64().is_some()
                || value.as_u64().is_some()
                || value
                    .as_number()
                    .and_then(parse_exact_i128)
                    .is_some()
                || value
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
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
            validate_supported_json_schema(&parsed).unwrap_or_else(|e| {
                panic!(
                    "registered action '{}' uses unsupported schema keyword: {e}",
                    act.name
                )
            });
        }

        let archive = reg.action("mail.archive").unwrap();
        assert!(validate_json_schema(
            archive.input_schema_json,
            &json!({"thread_ids": ["t1", "t2"]})
        )
        .is_ok());
        assert!(validate_json_schema(archive.input_schema_json, &json!({})).is_err());
        assert!(
            validate_json_schema(archive.input_schema_json, &json!({"thread_ids": []})).is_err()
        );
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

    #[test]
    fn extended_json_schema_keywords_exact_numerics_and_dos_bounds() {
        let schema = json!({
            "type": "object",
            "$defs": {
                "score": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 100
                }
            },
            "properties": {
                "score": { "$ref": "#/$defs/score" },
                "tag": { "type": "string", "minLength": 2, "maxLength": 5 },
                "tags": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": 2,
                    "uniqueItems": true
                },
                "kind": { "const": "summary" },
                "mode": {
                    "oneOf": [
                        { "type": "string", "enum": ["fast", "deep"] },
                        { "type": "integer", "exclusiveMinimum": 0 }
                    ]
                }
            },
            "required": ["score", "kind"],
            "additionalProperties": false
        });
        assert!(validate_supported_json_schema(&schema).is_ok());
        let schema_str = schema.to_string();

        assert!(validate_json_schema(
            &schema_str,
            &json!({"score": 50, "tag": "ok", "tags": ["a", "b"], "kind": "summary", "mode": "fast"})
        )
        .is_ok());
        assert!(validate_json_schema(&schema_str, &json!({"score": -1, "kind": "summary"})).is_err());
        assert!(validate_json_schema(&schema_str, &json!({"score": 101, "kind": "summary"})).is_err());
        assert!(validate_json_schema(&schema_str, &json!({"score": 10, "tag": "x", "kind": "summary"})).is_err());
        assert!(validate_json_schema(&schema_str, &json!({"score": 10, "tags": ["a","b","c"], "kind": "summary"})).is_err());
        assert!(validate_json_schema(&schema_str, &json!({"score": 10, "tags": ["a","a"], "kind": "summary"})).is_err());
        assert!(validate_json_schema(&schema_str, &json!({"score": 10, "kind": "other"})).is_err());
        assert!(validate_json_schema(&schema_str, &json!({"score": 10, "kind": "summary", "mode": 0})).is_err());

        // Exact `multipleOf` — rejects 1_000_000_001 for multipleOf: 2, rejects extreme-exponent
        // non-multiples fail-closed (no approximate f64 tolerance), and handles decimals cleanly!
        let mult_even = json!({"type": "integer", "multipleOf": 2}).to_string();
        assert!(validate_json_schema(&mult_even, &json!(1_000_000_000_i64)).is_ok());
        assert!(validate_json_schema(&mult_even, &json!(1_000_000_001_i64)).is_err());
        let mult_dec = json!({"type": "number", "multipleOf": 0.1}).to_string();
        assert!(validate_json_schema(&mult_dec, &json!(0.3)).is_ok());
        assert!(validate_json_schema(&mult_dec, &json!(0.35)).is_err());
        let mult_one = json!({"type": "number", "multipleOf": 1}).to_string();
        assert!(validate_json_schema(&mult_one, &json!(0.0)).is_ok());
        assert!(validate_json_schema(&mult_one, &json!(1e-31)).is_err());
        assert!(validate_supported_json_schema(&json!({"type": "number", "multipleOf": 1e-31})).is_err());
        assert!(
            validate_json_schema(
                &json!({"type": "number", "multipleOf": 1e-31}).to_string(),
                &json!(1.5e-31)
            )
            .is_err()
        );
        // Precision exhaustion on `1e31` MUST be `Fatal` so combinators (`not`, `oneOf`) NEVER
        // turn undecidable precision into false acceptance!
        assert!(
            validate_json_schema(&json!({"not": {"multipleOf": 1}}).to_string(), &json!(1e31))
                .is_err()
        );
        assert!(
            validate_json_schema(
                &json!({"oneOf": [{}, {"multipleOf": 1}]}).to_string(),
                &json!(1e31)
            )
            .is_err()
        );
        // Meanwhile `1e-31` is mathematically proven NOT a multiple of 1 (`0 < 1e-31 < 1`), so `not` succeeds!
        assert!(
            validate_json_schema(&json!({"not": {"multipleOf": 1}}).to_string(), &json!(1e-31))
                .is_ok()
        );

        // Exact >2^53 integer distinction in `const`/`enum`/`minimum`!
        let big_const = json!({"const": 9_007_199_254_740_992_i64}).to_string();
        assert!(validate_json_schema(&big_const, &json!(9_007_199_254_740_992_i64)).is_ok());
        assert!(validate_json_schema(&big_const, &json!(9_007_199_254_740_993_i64)).is_err());

        // Unsupported keywords rejected up front!
        assert!(
            validate_supported_json_schema(&json!({"type": "string", "pattern": "^[a-z]+$"}))
                .is_err()
        );
        assert!(
            validate_supported_json_schema(&json!({"$ref": "https://example.com/schema.json"}))
                .is_err()
        );

        // Cyclic `$ref` bomb rejected up front AND bounded in `validate_json_schema` even under `not`!
        let cyclic_bomb = json!({
            "$defs": {
                "x": {
                    "anyOf": [
                        {"$ref": "#/$defs/x"},
                        {"$ref": "#/$defs/x"},
                        {"$ref": "#/$defs/x"},
                        {"$ref": "#/$defs/x"}
                    ]
                }
            },
            "not": { "$ref": "#/$defs/x" }
        });
        assert!(validate_supported_json_schema(&cyclic_bomb).is_err());
        // Even if called directly, `validate_json_schema` hits fatal step/depth bound quickly and
        // `not` NEVER converts Fatal exhaustion into Ok(())!
        assert!(validate_json_schema(&cyclic_bomb.to_string(), &json!(1)).is_err());

        // Acyclic exponential DAG diamond (20 levels -> 2^20 paths) rejected up front by expanded budget!
        let mut defs = serde_json::Map::new();
        defs.insert("d0".into(), json!({"type": "string"}));
        for i in 1..=20 {
            let prev = format!("#/$defs/d{}", i - 1);
            defs.insert(
                format!("d{i}"),
                json!({"anyOf": [{"$ref": prev}, {"$ref": prev}]}),
            );
        }
        let dag_bomb = json!({
            "$defs": Value::Object(defs),
            "$ref": "#/$defs/d20"
        });
        assert!(validate_supported_json_schema(&dag_bomb).is_err());
    }
}
