use serde_json::Value;

// The validator: the part of JSON Schema 2020-12 the loss-report schema uses.

/// Keywords that say something about a value and are checked.
const CHECKED: [&str; 14] = [
    "type",
    "const",
    "enum",
    "required",
    "properties",
    "additionalProperties",
    "patternProperties",
    "items",
    "minimum",
    "maxItems",
    "$ref",
    "$defs",
    "oneOf",
    "minItems",
];

/// Keywords that only annotate.
const ANNOTATIONS: [&str; 4] = ["$schema", "title", "description", "x-oadec-kind-class"];

fn type_matches(name: &str, v: &Value) -> bool {
    match name {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "null" => v.is_null(),
        other => panic!("the validator knows no type {other}"),
    }
}

/// The one pattern the schema uses for a property name.
fn pattern_matches(pattern: &str, name: &str) -> bool {
    match pattern {
        "^[0-9]+$" => !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()),
        other => panic!("the validator knows no pattern {other}"),
    }
}

fn resolve<'a>(root: &'a Value, reference: &str) -> &'a Value {
    let name = reference.strip_prefix("#/$defs/").unwrap_or_else(|| {
        panic!("the validator follows only #/$defs/ references, not {reference}")
    });
    root["$defs"]
        .get(name)
        .unwrap_or_else(|| panic!("{reference} names no definition"))
}

/// Every way `value` breaks `schema`, as `path: what`.
pub fn validate(root: &Value, schema: &Value, value: &Value, path: &str, errors: &mut Vec<String>) {
    let Some(rules) = schema.as_object() else {
        panic!("{path}: a schema is an object");
    };
    for key in rules.keys() {
        assert!(
            CHECKED.contains(&key.as_str()) || ANNOTATIONS.contains(&key.as_str()),
            "{path}: the validator does not check the keyword {key}; teach it before the schema uses it"
        );
    }
    if let Some(branches) = rules.get("oneOf").and_then(Value::as_array) {
        let matches = branches
            .iter()
            .filter(|branch| {
                let mut branch_errors = Vec::new();
                validate(root, branch, value, path, &mut branch_errors);
                branch_errors.is_empty()
            })
            .count();
        if matches != 1 {
            errors.push(format!("{path}: matched {matches} of the oneOf branches"));
        }
    }
    if let Some(min) = rules.get("minItems").and_then(Value::as_u64)
        && value
            .as_array()
            .is_some_and(|items| (items.len() as u64) < min)
    {
        errors.push(format!("{path}: expected at least {min} items"));
    }
    if let Some(reference) = rules.get("$ref").and_then(Value::as_str) {
        validate(root, resolve(root, reference), value, path, errors);
    }
    if let Some(types) = rules.get("type") {
        let ok = match types {
            Value::String(t) => type_matches(t, value),
            Value::Array(ts) => ts.iter().any(|t| type_matches(t.as_str().unwrap(), value)),
            _ => panic!("{path}: type is a name or a list of names"),
        };
        if !ok {
            errors.push(format!("{path}: {value} is not of type {types}"));
            return;
        }
    }
    if let Some(Value::Array(allowed)) = rules.get("enum")
        && !allowed.contains(value)
    {
        errors.push(format!(
            "{path}: {value} is not one of {}",
            Value::Array(allowed.clone())
        ));
    }
    if let Some(only) = rules.get("const")
        && value != only
    {
        errors.push(format!("{path}: {value} is not {only}"));
    }
    if let Some(min) = rules.get("minimum").and_then(Value::as_i64)
        && let Some(n) = value.as_i64().or_else(|| value.as_u64().map(|_| i64::MAX))
        && n < min
    {
        errors.push(format!("{path}: {n} is below {min}"));
    }
    if let Value::Array(items) = value {
        if let Some(max) = rules.get("maxItems").and_then(Value::as_u64)
            && items.len() as u64 > max
        {
            errors.push(format!("{path}: {} items, more than {max}", items.len()));
        }
        if let Some(item) = rules.get("items") {
            for (i, v) in items.iter().enumerate() {
                validate(root, item, v, &format!("{path}[{i}]"), errors);
            }
        }
    }
    if let Value::Object(map) = value {
        if let Some(Value::Array(required)) = rules.get("required") {
            for name in required {
                let name = name.as_str().unwrap();
                if !map.contains_key(name) {
                    errors.push(format!("{path}: {name} is missing"));
                }
            }
        }
        let properties = rules.get("properties").and_then(Value::as_object);
        let patterns = rules.get("patternProperties").and_then(Value::as_object);
        for (name, v) in map {
            let at = format!("{path}.{name}");
            let mut known = false;
            if let Some(s) = properties.and_then(|p| p.get(name)) {
                known = true;
                validate(root, s, v, &at, errors);
            }
            for (pattern, s) in patterns.into_iter().flatten() {
                if pattern_matches(pattern, name) {
                    known = true;
                    validate(root, s, v, &at, errors);
                }
            }
            if !known && rules.get("additionalProperties") == Some(&Value::Bool(false)) {
                errors.push(format!("{at}: no such property"));
            } else if !known
                && let Some(schema @ Value::Object(_)) = rules.get("additionalProperties")
            {
                validate(root, schema, v, &at, errors);
            }
        }
    }
}
