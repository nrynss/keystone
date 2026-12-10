//! Tool input schemas in the subset Gemini's function calling accepts.
//!
//! schemars emits full JSON Schema (`$defs`/`$ref`, `oneOf` with `const`, type arrays,
//! `additionalProperties`). Gemini accepts only an OpenAPI-3.0-style subset and rejects the whole
//! `tools/list` otherwise. [`gemini_compatible`] rewrites a schema into that subset without
//! changing what it accepts in any way the client needs; Keystone validates every input in Rust
//! anyway, so dropping a keyword here never loosens a check.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use serde_json::{Map, Value, json};

/// Keys kept on a schema node; everything else is dropped.
const KEPT: &[&str] = &[
    "type",
    "description",
    "properties",
    "required",
    "items",
    "enum",
    "anyOf",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "nullable",
];

/// The only `format` values Gemini accepts.
const FORMATS: &[&str] = &["int32", "int64", "float", "double", "date-time"];

/// Rewrite `schema` into the Gemini-compatible subset (see the module docs).
///
/// Panics on a recursive `$ref` (ours are not recursive) or a `$ref` that is not
/// `#/$defs/Name` pointing at a definition in this schema.
pub fn gemini_compatible(schema: &Map<String, Value>) -> Map<String, Value> {
    let mut defs = Map::new();
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(d)) = schema.get(key) {
            defs.extend(d.clone());
        }
    }
    convert(schema, &defs, &mut Vec::new())
}

/// Apply [`gemini_compatible`] to every tool's input schema in `router`.
pub fn rewrite_router<S>(router: &mut ToolRouter<S>) {
    for route in router.map.values_mut() {
        let converted = gemini_compatible(&route.attr.input_schema);
        route.attr.input_schema = Arc::new(converted);
    }
}

fn convert(
    node: &Map<String, Value>,
    defs: &Map<String, Value>,
    stack: &mut Vec<String>,
) -> Map<String, Value> {
    // Inline a `$ref`: the definition first, then the node's own sibling keys over it.
    if let Some(r) = node.get("$ref") {
        let name = r
            .as_str()
            .and_then(|s| {
                s.strip_prefix("#/$defs/")
                    .or_else(|| s.strip_prefix("#/definitions/"))
            })
            .unwrap_or_else(|| panic!("unsupported $ref {r}"));
        assert!(
            !stack.iter().any(|n| n == name),
            "recursive $ref to {name}: schemas must not be recursive"
        );
        let def = defs
            .get(name)
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("$ref to missing definition {name}"));
        let mut merged = def.clone();
        for (k, v) in node {
            if k != "$ref" {
                merged.insert(k.clone(), v.clone());
            }
        }
        stack.push(name.to_owned());
        let out = convert(&merged, defs, stack);
        stack.pop();
        return out;
    }

    let mut out = Map::new();
    for (key, value) in node {
        match key.as_str() {
            // A map of field name to schema: recurse into the values, keep the names as they are.
            "properties" => {
                if let Value::Object(props) = value {
                    let props = props
                        .iter()
                        .map(|(name, s)| (name.clone(), convert_value(s, defs, stack)))
                        .collect();
                    out.insert(key.clone(), Value::Object(props));
                }
            }
            "items" => {
                out.insert(key.clone(), convert_value(value, defs, stack));
            }
            "anyOf" | "oneOf" => {
                if let Value::Array(variants) = value {
                    let variants = variants
                        .iter()
                        .map(|s| convert_value(s, defs, stack))
                        .collect();
                    out.insert("anyOf".into(), Value::Array(variants));
                }
            }
            "const" => {
                out.insert("enum".into(), json!([value]));
            }
            "type" => match value {
                Value::Array(types) => {
                    let mut non_null = types.iter().filter(|t| t.as_str() != Some("null"));
                    // More than one non-null type would need an anyOf; we keep the first. That
                    // does not occur in our schemas.
                    if let Some(first) = non_null.next() {
                        out.insert("type".into(), first.clone());
                    }
                    if types.iter().any(|t| t.as_str() == Some("null")) {
                        out.insert("nullable".into(), Value::Bool(true));
                    }
                }
                other => {
                    out.insert("type".into(), other.clone());
                }
            },
            "format" => {
                if value.as_str().is_some_and(|f| FORMATS.contains(&f)) {
                    out.insert(key.clone(), value.clone());
                }
            }
            k if KEPT.contains(&k) => {
                out.insert(key.clone(), value.clone());
            }
            _ => {}
        }
    }
    collapse_null_variant(&mut out);
    out
}

fn convert_value(value: &Value, defs: &Map<String, Value>, stack: &mut Vec<String>) -> Value {
    match value {
        Value::Object(o) => Value::Object(convert(o, defs, stack)),
        other => other.clone(),
    }
}

/// `anyOf: [X, {type: null}]` (an `Option` of a struct) becomes `X` with `nullable: true`.
fn collapse_null_variant(node: &mut Map<String, Value>) {
    let Some(Value::Array(variants)) = node.get("anyOf") else {
        return;
    };
    // A bare `{type: "null"}` variant.
    let is_null = |v: &Value| {
        v.as_object()
            .is_some_and(|o| o.len() == 1 && o.get("type") == Some(&json!("null")))
    };
    if !variants.iter().any(is_null) {
        return;
    }
    let rest: Vec<Value> = variants.iter().filter(|v| !is_null(v)).cloned().collect();
    node.insert("nullable".into(), Value::Bool(true));
    match rest.as_slice() {
        [Value::Object(only)] => {
            node.remove("anyOf");
            for (k, v) in only {
                node.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        _ => {
            node.insert("anyOf".into(), Value::Array(rest));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::StudyServer;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    /// Walk a schema; fail on any forbidden key (never keys under `properties`, which are field
    /// names) or a non-string `type`.
    fn assert_clean(node: &Value, path: &str) {
        let Value::Object(o) = node else { return };
        for (k, v) in o {
            let here = format!("{path}/{k}");
            match k.as_str() {
                "$ref" | "$defs" | "$schema" | "oneOf" | "const" | "additionalProperties" => {
                    panic!("forbidden key at {here}")
                }
                "type" => assert!(v.is_string(), "non-string type at {here}: {v}"),
                "properties" => {
                    for (name, s) in v.as_object().unwrap() {
                        assert_clean(s, &format!("{here}/{name}"));
                    }
                }
                _ => match v {
                    Value::Object(_) => assert_clean(v, &here),
                    Value::Array(a) => a
                        .iter()
                        .enumerate()
                        .for_each(|(i, s)| assert_clean(s, &format!("{here}/{i}"))),
                    _ => {}
                },
            }
        }
    }

    fn router() -> ToolRouter<StudyServer> {
        StudyServer::schema_safe_router()
    }

    #[test]
    fn every_real_tool_is_clean() {
        let r = router();
        assert!(!r.map.is_empty());
        for (name, route) in &r.map {
            assert_clean(&Value::Object((*route.attr.input_schema).clone()), name);
        }
    }

    #[test]
    fn add_questions_keeps_its_meaning() {
        let r = router();
        let route = r.map.get("add_questions").expect("add_questions exists");
        let s = &route.attr.input_schema;
        let item = &s["properties"]["questions"]["items"];
        let variants = item["anyOf"].as_array().expect("anyOf on question items");
        assert_eq!(variants.len(), 4);
        let kinds: Vec<&str> = variants
            .iter()
            .map(|v| v["properties"]["kind"]["enum"][0].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["mcq", "numeric", "short_exact", "free_text"]);
        let mcq = variants
            .iter()
            .find(|v| v["properties"]["kind"]["enum"][0] == "mcq")
            .unwrap();
        let required: Vec<&str> = mcq["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for field in ["kind", "concept_id", "prompt", "choices", "correct_choice"] {
            assert!(
                required.contains(&field),
                "mcq requires {field}: {required:?}"
            );
        }
        // The choices' own definition was inlined too.
        assert!(mcq["properties"]["choices"]["items"]["properties"].is_object());
    }

    #[test]
    fn inlines_refs_and_drops_defs() {
        let out = gemini_compatible(&obj(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": { "a": { "$ref": "#/$defs/A", "description": "mine" } },
            "$defs": { "A": { "type": "string", "title": "A", "description": "theirs" } }
        })));
        assert_eq!(
            Value::Object(out),
            json!({"type": "object", "properties": {"a": {"type": "string", "description": "mine"}}})
        );
    }

    #[test]
    fn inlines_nested_refs() {
        let out = gemini_compatible(&obj(json!({
            "type": "object",
            "properties": { "a": { "$ref": "#/$defs/A" } },
            "$defs": {
                "A": { "type": "array", "items": { "$ref": "#/$defs/B" } },
                "B": { "type": "integer", "format": "uint32", "minimum": 0 }
            }
        })));
        assert_eq!(
            out["properties"]["a"],
            json!({"type": "array", "items": {"type": "integer", "minimum": 0}})
        );
    }

    #[test]
    #[should_panic(expected = "recursive $ref")]
    fn recursive_ref_panics() {
        gemini_compatible(&obj(json!({
            "$ref": "#/$defs/A",
            "$defs": { "A": { "type": "object", "properties": { "x": { "$ref": "#/$defs/A" } } } }
        })));
    }

    #[test]
    fn one_of_and_const() {
        let out = gemini_compatible(&obj(json!({
            "oneOf": [
                { "type": "object", "properties": { "kind": { "type": "string", "const": "a" } } },
                { "type": "object", "properties": { "kind": { "const": "b" } } }
            ]
        })));
        assert!(!out.contains_key("oneOf"));
        let v = out["anyOf"].as_array().unwrap();
        assert_eq!(
            v[0]["properties"]["kind"],
            json!({"type": "string", "enum": ["a"]})
        );
        assert_eq!(v[1]["properties"]["kind"], json!({"enum": ["b"]}));
    }

    #[test]
    fn nullable_types_and_formats() {
        let out = gemini_compatible(&obj(json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "s": { "type": ["string", "null"], "default": null },
                "n": { "type": ["integer", "null"], "format": "uint32", "minimum": 0 },
                "i": { "type": "integer", "format": "int64" }
            }
        })));
        assert!(!out.contains_key("additionalProperties"));
        assert_eq!(
            out["properties"]["s"],
            json!({"type": "string", "nullable": true})
        );
        assert_eq!(
            out["properties"]["n"],
            json!({"type": "integer", "nullable": true, "minimum": 0})
        );
        assert_eq!(
            out["properties"]["i"],
            json!({"type": "integer", "format": "int64"})
        );
    }

    #[test]
    fn option_of_struct_becomes_nullable() {
        let out = gemini_compatible(&obj(json!({
            "properties": { "o": { "anyOf": [ { "$ref": "#/$defs/A" }, { "type": "null" } ] } },
            "$defs": { "A": { "type": "object" } }
        })));
        assert_eq!(
            out["properties"]["o"],
            json!({"type": "object", "nullable": true})
        );
    }

    #[test]
    fn property_named_like_a_keyword_survives() {
        let out = gemini_compatible(&obj(json!({
            "type": "object",
            "properties": {
                "default": { "type": "string", "description": "exact  text" },
                "format": { "type": "string" },
                "title": { "type": "string" }
            },
            "required": ["default"]
        })));
        let props = out["properties"].as_object().unwrap();
        assert_eq!(
            props.keys().collect::<Vec<_>>(),
            ["default", "format", "title"]
        );
        assert_eq!(props["default"]["description"], "exact  text");
        assert_eq!(out["required"], json!(["default"]));
    }
}
