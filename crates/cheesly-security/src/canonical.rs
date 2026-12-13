use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Deterministic canonical JSON serialization:
/// - All object keys recursively sorted lexicographically
/// - Compact encoding with no insignificant whitespace
///
/// Guarantees bit-for-bit identical signing payloads.
pub fn canonical_json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    let raw = serde_json::to_value(value)?;
    let normalized = sort_value(raw);
    serde_json::to_vec(&normalized)
}

fn sort_value(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, val) in map {
                sorted.insert(k, sort_value(val));
            }
            let mut out = Map::with_capacity(sorted.len());
            for (k, val) in sorted {
                out.insert(k, val);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(sort_value).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_sorts_nested_keys_deterministically() {
        let a = json!({"z": 1, "a": {"d": 2, "b": 3}});
        let b = json!({"a": {"b": 3, "d": 2}, "z": 1});
        assert_eq!(
            canonical_json_bytes(&a).unwrap(),
            canonical_json_bytes(&b).unwrap()
        );
    }
}
