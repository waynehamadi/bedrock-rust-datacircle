//! JSON as the SDK holds it: a tool's input schema and a tool use's input are `aws_smithy_types::Document`s.

use aws_smithy_types::{Document, Number};
use serde_json::{Map, Value};

/// `value` as a Document, for a tool spec's input schema or a streamed tool use's input.
pub fn to_document(value: &Value) -> Document {
    match value {
        Value::Null => Document::Null,
        Value::Bool(b) => Document::Bool(*b),
        Value::Number(n) => Document::Number(if let Some(u) = n.as_u64() {
            Number::PosInt(u)
        } else if let Some(i) = n.as_i64() {
            Number::NegInt(i)
        } else {
            Number::Float(n.as_f64().unwrap_or_default())
        }),
        Value::String(s) => Document::String(s.clone()),
        Value::Array(items) => Document::Array(items.iter().map(to_document).collect()),
        Value::Object(map) => Document::Object(map.iter().map(|(k, v)| (k.clone(), to_document(v))).collect()),
    }
}

/// `document` as JSON, as the model sent it: a tool use's input. A float JSON can't hold (NaN) is null.
pub fn to_value(document: &Document) -> Value {
    match document {
        Document::Null => Value::Null,
        Document::Bool(b) => Value::Bool(*b),
        Document::Number(Number::PosInt(u)) => Value::from(*u),
        Document::Number(Number::NegInt(i)) => Value::from(*i),
        Document::Number(Number::Float(f)) => serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number),
        Document::String(s) => Value::String(s.clone()),
        Document::Array(items) => Value::Array(items.iter().map(to_value).collect()),
        Document::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), to_value(v))).collect::<Map<_, _>>())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips() {
        let value = json!({"slug": "email-finder", "limit": 3, "low": -2, "share": 0.5, "on": true, "none": null,
                           "list": ["a", 1]});
        assert_eq!(to_value(&to_document(&value)), value);
        assert_eq!(to_value(&Document::Number(Number::Float(f64::NAN))), Value::Null);
    }
}
