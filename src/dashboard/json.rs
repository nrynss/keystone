//! Relate values and query results as JSON.

use relate::{QueryResult, Value};
use serde_json::{Map, Number, json};

/// A Relate value as JSON. Timestamps and dates become their ISO strings; graph entities (which
/// no dashboard query returns) become their display text rather than failing.
pub fn value(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => json!(null),
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(f) => Number::from_f64(*f).map_or(json!(null), serde_json::Value::Number),
        Value::String(s) => json!(&**s),
        Value::List(items) => items.iter().map(value).collect(),
        Value::Map(m) => m.iter().map(|(k, v)| (k.clone(), value(v))).collect(),
        other => json!(other.to_display_string()),
    }
}

/// Each row as an object keyed by the query's `RETURN` aliases.
pub fn rows(r: &QueryResult) -> Vec<serde_json::Value> {
    r.rows
        .iter()
        .map(|row| {
            let obj: Map<String, serde_json::Value> = r
                .header
                .columns
                .iter()
                .zip(row)
                .map(|(c, v)| (c.clone(), value(v)))
                .collect();
            serde_json::Value::Object(obj)
        })
        .collect()
}
