//! The shape numbers of one captured request: counts of what the request held and asked for,
//! and of the tool calls its answer made. Numbers only; no text leaves this module.

use huddle_history::Shape;
use serde_json::Value;

/// The numbers of `request` (the parsed body) and `answer` (the answer bytes, a JSON body or an
/// event stream). A request that is not a JSON object gives no numbers. A number the request
/// does not state is 0 for a count and `None` for a setting or a missing answer.
pub fn shape_of(request: &Value, answer: &[u8]) -> Shape {
    let Value::Object(root) = request else {
        return Shape::default();
    };
    let messages = root.get("messages").and_then(Value::as_array);
    let blocks = || {
        messages
            .into_iter()
            .flatten()
            .filter_map(|message| message.get("content")?.as_array())
            .flatten()
    };
    let of_type = |kind: &str| {
        let found =
            blocks().filter(|block| block.get("type").and_then(Value::as_str) == Some(kind));
        number(found.count())
    };
    let thinking = root.get("thinking");
    let thinking_type = thinking.and_then(|t| t.get("type")).and_then(Value::as_str);
    Shape {
        msgs: number(messages.map_or(0, Vec::len)),
        tools: number(
            root.get("tools")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
        ),
        tool_uses: of_type("tool_use"),
        tool_results: of_type("tool_result"),
        system_bytes: number(root.get("system").map_or(0, serialized_len)),
        last_user_bytes: messages
            .into_iter()
            .flatten()
            .rfind(|message| message.get("role").and_then(Value::as_str) == Some("user"))
            .and_then(|message| number(serialized_len(message))),
        images: of_type("image"),
        docs: of_type("document"),
        max_tokens: root.get("max_tokens").and_then(Value::as_i64),
        thinking: Some(i64::from(matches!(
            thinking_type,
            Some("enabled" | "adaptive")
        ))),
        thinking_budget: thinking
            .and_then(|t| t.get("budget_tokens"))
            .and_then(Value::as_i64),
        answer_tool_calls: answer_tool_calls(answer),
    }
}

fn number(count: usize) -> Option<i64> {
    i64::try_from(count).ok()
}

fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

/// `tool_use` blocks of the answer: in a JSON body's `content`, or one `content_block_start`
/// event each in an event stream. `None` when the answer is empty or neither form.
fn answer_tool_calls(answer: &[u8]) -> Option<i64> {
    if answer.is_empty() {
        return None;
    }
    if let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(answer) {
        let calls = body
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|block| is_tool_use(block))
            .count();
        return number(calls);
    }
    let mut events = 0;
    let mut calls = 0;
    for line in answer.split(|byte| *byte == b'\n') {
        let Some(data) = line.strip_prefix(b"data:") else {
            continue;
        };
        let Ok(event) = serde_json::from_slice::<Value>(data.trim_ascii()) else {
            continue;
        };
        events += 1;
        if event.get("type").and_then(Value::as_str) == Some("content_block_start")
            && event.get("content_block").is_some_and(is_tool_use)
        {
            calls += 1;
        }
    }
    if events == 0 { None } else { number(calls) }
}

fn is_tool_use(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("tool_use")
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    fn text(body: &str) -> Value {
        json!({"role": "user", "content": body})
    }

    #[test]
    fn x109_counts_messages_tools_and_blocks() {
        let request = json!({
            "model": "claude-opus-5-5",
            "max_tokens": 4096,
            "thinking": {"type": "enabled", "budget_tokens": 2000},
            "tools": [{"name": "a"}, {"name": "b"}],
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "ok"},
                    {"type": "tool_use", "id": "1", "name": "a", "input": {}},
                    {"type": "tool_use", "id": "2", "name": "b", "input": {}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "1", "content": "x"},
                    {"type": "tool_result", "tool_use_id": "2", "content": "y"},
                    {"type": "text", "text": "go"}
                ]}
            ]
        });
        let shape = shape_of(&request, b"");
        assert_eq!(shape.msgs, Some(3));
        assert_eq!(shape.tools, Some(2));
        assert_eq!(shape.tool_uses, Some(2));
        assert_eq!(shape.tool_results, Some(2));
        assert_eq!(shape.max_tokens, Some(4096));
        assert_eq!(shape.thinking, Some(1));
        assert_eq!(shape.thinking_budget, Some(2000));
        let last = json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "1", "content": "x"},
            {"type": "tool_result", "tool_use_id": "2", "content": "y"},
            {"type": "text", "text": "go"}
        ]});
        assert_eq!(
            shape.last_user_bytes,
            Some(serde_json::to_vec(&last).unwrap().len() as i64)
        );
        assert_eq!(shape.answer_tool_calls, None, "no answer, no count");
    }

    #[test]
    fn x109_a_string_system_counts_its_bytes() {
        let request = json!({"system": "be brief", "messages": [text("hi")]});
        let serialized = serde_json::to_vec(&json!("be brief")).unwrap().len() as i64;
        assert_eq!(shape_of(&request, b"").system_bytes, Some(serialized));
        let blocks = json!({"system": [{"type": "text", "text": "be brief"}], "messages": []});
        let serialized = serde_json::to_vec(&json!([{"type": "text", "text": "be brief"}]))
            .unwrap()
            .len() as i64;
        assert_eq!(shape_of(&blocks, b"").system_bytes, Some(serialized));
        let none = json!({"messages": []});
        assert_eq!(shape_of(&none, b"").system_bytes, Some(0));
        assert_eq!(shape_of(&none, b"").thinking, Some(0));
        assert_eq!(shape_of(&none, b"").last_user_bytes, None);
    }

    #[test]
    fn x109_images_and_documents_are_counted_by_block_type() {
        let request = json!({"messages": [
            {"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "data": "AAAA"}},
                {"type": "image", "source": {"type": "url", "url": "x"}},
                {"type": "document", "source": {"type": "base64", "data": "BBBB"}},
                {"type": "text", "text": "image document"}
            ]}
        ]});
        let shape = shape_of(&request, b"");
        assert_eq!((shape.images, shape.docs), (Some(2), Some(1)));
        let adaptive = json!({"thinking": {"type": "adaptive"}, "messages": []});
        let shape = shape_of(&adaptive, b"");
        assert_eq!((shape.thinking, shape.thinking_budget), (Some(1), None));
        let off = json!({"thinking": {"type": "disabled"}, "messages": []});
        assert_eq!(shape_of(&off, b"").thinking, Some(0));
    }

    #[test]
    fn x109_answer_tool_calls_count_in_json_and_sse() {
        let request = json!({"messages": []});
        let body = br#"{"type":"message","content":[{"type":"text","text":"a"},{"type":"tool_use","id":"1","name":"a","input":{}},{"type":"tool_use","id":"2","name":"b","input":{}}]}"#;
        assert_eq!(shape_of(&request, body).answer_tool_calls, Some(2));
        let sse = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"1\",\"name\":\"a\",\"input\":{}}}\n\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"type\\\":\\\"tool_use\\\"}\"}}\n\n";
        assert_eq!(shape_of(&request, sse).answer_tool_calls, Some(1));
        let plain = br#"{"type":"error","error":{"type":"overloaded_error"}}"#;
        assert_eq!(shape_of(&request, plain).answer_tool_calls, Some(0));
        assert_eq!(shape_of(&request, b"not an answer").answer_tool_calls, None);
    }

    #[test]
    fn x109_a_body_that_is_not_json_gives_no_numbers() {
        assert_eq!(shape_of(&Value::Null, b""), Shape::default());
        assert_eq!(shape_of(&json!([1, 2]), b""), Shape::default());
        assert_eq!(shape_of(&json!("text"), b""), Shape::default());
    }
}
