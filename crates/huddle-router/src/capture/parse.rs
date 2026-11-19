//! Splits a request body into the elements the recorder stores: each system block, each tool and
//! each message, as canonical JSON with every `cache_control` mark removed. Claude Code moves
//! that mark between turns, so an element's bytes, and its hash, must not depend on it.

use serde_json::Value;

/// The elements of one request body, each one JSON value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Split {
    pub system: Vec<Vec<u8>>,
    pub tools: Vec<Vec<u8>>,
    pub messages: Vec<Vec<u8>>,
}

/// Splits `body`; `None` when it is not a JSON object.
pub fn split(body: &[u8]) -> Option<Split> {
    split_value(serde_json::from_slice(body).ok()?)
}

/// Splits a body already parsed; `None` when it is not a JSON object.
pub fn split_value(body: Value) -> Option<Split> {
    let Value::Object(mut root) = body else {
        return None;
    };
    Some(Split {
        system: elements(root.remove("system")),
        tools: elements(root.remove("tools")),
        messages: elements(root.remove("messages")),
    })
}

/// An array is one element per item; any other value (a string `system`) is one element.
fn elements(value: Option<Value>) -> Vec<Vec<u8>> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.into_iter().map(canonical).collect(),
        Some(other) => vec![canonical(other)],
    }
}

fn canonical(mut value: Value) -> Vec<u8> {
    strip_cache_control(&mut value);
    serde_json::to_vec(&value).unwrap_or_default()
}

fn strip_cache_control(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| key != "cache_control");
            map.values_mut().for_each(strip_cache_control);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_cache_control),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x106_cache_control_does_not_change_an_elements_hash() {
        let plain = br#"{"system":[{"type":"text","text":"be brief"}],"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]}"#;
        let marked = br#"{"system":[{"type":"text","text":"be brief","cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]}"#;
        let (plain, marked) = (split(plain).expect("plain"), split(marked).expect("marked"));
        assert_eq!(plain.system, marked.system);
        assert_eq!(plain.messages, marked.messages);
        assert!(!String::from_utf8_lossy(&marked.messages[0]).contains("cache_control"));
    }

    #[test]
    fn x106_a_string_system_is_one_element() {
        let split =
            split(br#"{"system":"be brief","tools":[{"name":"a"},{"name":"b"}],"messages":[]}"#)
                .expect("object");
        assert_eq!(split.system, vec![br#""be brief""#.to_vec()]);
        assert_eq!(split.tools.len(), 2);
        assert!(split.messages.is_empty());
    }

    #[test]
    fn x109_split_value_gives_what_split_gives() {
        let body =
            br#"{"system":"s","tools":[{"name":"a"}],"messages":[{"role":"user","content":"hi"}]}"#;
        let value = serde_json::from_slice(body).expect("json");
        assert_eq!(split_value(value), split(body));
        assert!(split_value(Value::Null).is_none());
    }

    #[test]
    fn x106_a_body_that_is_not_json_gives_none() {
        assert!(split(b"not json at all").is_none());
        assert!(split(b"[1,2]").is_none());
        assert!(split(b"").is_none());
    }
}
