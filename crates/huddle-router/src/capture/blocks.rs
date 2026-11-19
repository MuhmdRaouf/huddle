//! A streamed answer as readable text: the event stream's deltas joined per content block, so a
//! secret the model sends in pieces is whole again before it is blanked and stored.
//!
//! The text is one section per block in index order, each a label line (`text`, `thinking`,
//! `tool_use <tool name>`) then its text; then one `error` section per error event; then
//! `stop: <reason>`. Sections are separated by a blank line. Usage, signatures and citations
//! are not kept.

use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// A stream joined into text, and whether a frame was skipped because its data did not parse.
#[derive(Debug, PartialEq, Eq)]
pub struct Reassembled {
    pub text: Vec<u8>,
    pub skipped: bool,
}

/// One content block: its label line and its text so far.
#[derive(Default)]
struct Block {
    label: String,
    text: String,
}

/// What the parsed events hold, in the order they are written out.
#[derive(Default)]
struct Answer {
    blocks: BTreeMap<u64, Block>,
    errors: Vec<String>,
    stop: Option<String>,
}

/// The text of an event stream, or `None` when no frame's data parsed.
pub fn reassemble(stream: &[u8]) -> Option<Reassembled> {
    let mut answer = Answer::default();
    let mut parsed = false;
    let mut skipped = false;
    for data in frames(stream) {
        match serde_json::from_slice::<Value>(&data) {
            Ok(event) => {
                parsed = true;
                answer.apply(&event);
            }
            Err(_) => skipped = true,
        }
    }
    parsed.then(|| Reassembled {
        text: answer.text().into_bytes(),
        skipped,
    })
}

/// The joined `data:` lines of each frame that has any, one frame at a time. A frame ends at a
/// blank line; `\r\n` line ends count as `\n`; every other field is ignored. A frame with one
/// `data:` line borrows it from the stream.
///
/// A secret split across a frame that does not parse is stored joined and not blanked: the
/// reassembly skips that frame, so only a corrupt upstream produces it.
fn frames(stream: &[u8]) -> impl Iterator<Item = Cow<'_, [u8]>> {
    let mut lines = stream.split(|&byte| byte == b'\n');
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let mut data: Option<Cow<'_, [u8]>> = None;
        loop {
            let Some(line) = lines.next() else {
                done = true;
                return data;
            };
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                if data.is_some() {
                    return data;
                }
            } else if let Some(value) = line.strip_prefix(b"data:") {
                let value = value.strip_prefix(b" ").unwrap_or(value);
                match &mut data {
                    Some(joined) => {
                        let joined = joined.to_mut();
                        joined.push(b'\n');
                        joined.extend_from_slice(value);
                    }
                    None => data = Some(Cow::Borrowed(value)),
                }
            }
        }
    })
}

impl Answer {
    fn apply(&mut self, event: &Value) {
        let index = event["index"].as_u64().unwrap_or(0);
        match event["type"].as_str() {
            Some("content_block_start") => {
                let content = &event["content_block"];
                let kind = content["type"].as_str().unwrap_or("block");
                let block = self.blocks.entry(index).or_default();
                block.label = match content["name"].as_str() {
                    Some(name) => format!("{kind} {name}"),
                    None => kind.to_string(),
                };
                for field in ["text", "thinking"] {
                    block.text.push_str(content[field].as_str().unwrap_or(""));
                }
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let (label, field) = match delta["type"].as_str() {
                    Some("text_delta") => ("text", "text"),
                    Some("thinking_delta") => ("thinking", "thinking"),
                    Some("input_json_delta") => ("tool_use", "partial_json"),
                    _ => return,
                };
                let block = self.blocks.entry(index).or_default();
                if block.label.is_empty() {
                    block.label = label.to_string();
                }
                block.text.push_str(delta[field].as_str().unwrap_or(""));
            }
            Some("message_delta") => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(reason.to_string());
                }
            }
            Some("error") => {
                let message = event["error"]["message"].as_str().unwrap_or("");
                self.errors.push(message.to_string());
            }
            _ => {}
        }
    }

    fn text(self) -> String {
        let mut sections: Vec<String> = self
            .blocks
            .into_values()
            .map(|block| format!("{}\n{}", block.label, block.text))
            .collect();
        sections.extend(
            self.errors
                .iter()
                .map(|message| format!("error\n{message}")),
        );
        sections.extend(self.stop.map(|reason| format!("stop: {reason}")));
        sections.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn frame(data: &Value) -> String {
        let name = data["type"].as_str().unwrap_or("message");
        format!("event: {name}\ndata: {data}\n\n")
    }

    fn start(index: u64, block: Value) -> Value {
        json!({"type": "content_block_start", "index": index, "content_block": block})
    }

    fn delta(index: u64, delta: Value) -> Value {
        json!({"type": "content_block_delta", "index": index, "delta": delta})
    }

    fn text(index: u64, piece: &str) -> Value {
        delta(index, json!({"type": "text_delta", "text": piece}))
    }

    fn stream(events: &[Value]) -> Vec<u8> {
        events.iter().map(frame).collect::<String>().into_bytes()
    }

    fn joined(bytes: &[u8]) -> Reassembled {
        reassemble(bytes).expect("the stream reassembles")
    }

    fn as_text(found: &Reassembled) -> &str {
        std::str::from_utf8(&found.text).expect("utf8")
    }

    #[test]
    fn x146_text_deltas_join_per_block() {
        let bytes = stream(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 3}}}),
            start(0, json!({"type": "text", "text": ""})),
            text(0, "Hello, "),
            text(0, "wor"),
            text(0, "ld"),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 4}}),
            json!({"type": "message_stop"}),
        ]);
        let found = joined(&bytes);
        assert_eq!(as_text(&found), "text\nHello, world\n\nstop: end_turn");
        assert!(!found.skipped);
    }

    #[test]
    fn x146_thinking_and_tool_input_join_per_block() {
        let bytes = stream(&[
            start(0, json!({"type": "thinking", "thinking": ""})),
            delta(0, json!({"type": "thinking_delta", "thinking": "look "})),
            delta(0, json!({"type": "thinking_delta", "thinking": "it up"})),
            delta(
                0,
                json!({"type": "signature_delta", "signature": "c2lnbmVk"}),
            ),
            start(
                1,
                json!({"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}}),
            ),
            delta(
                1,
                json!({"type": "input_json_delta", "partial_json": "{\"query\": \"ru"}),
            ),
            delta(
                1,
                json!({"type": "input_json_delta", "partial_json": "st\"}"}),
            ),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
        ]);
        assert_eq!(
            as_text(&joined(&bytes)),
            "thinking\nlook it up\n\ntool_use lookup\n{\"query\": \"rust\"}\n\nstop: tool_use"
        );
    }

    #[test]
    fn x146_blocks_keep_index_order_when_interleaved() {
        let bytes = stream(&[
            start(1, json!({"type": "text", "text": ""})),
            start(0, json!({"type": "thinking", "thinking": ""})),
            text(1, "second "),
            delta(0, json!({"type": "thinking_delta", "thinking": "first "})),
            text(1, "block"),
            delta(0, json!({"type": "thinking_delta", "thinking": "block"})),
            json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
        ]);
        assert_eq!(
            as_text(&joined(&bytes)),
            "thinking\nfirst block\n\ntext\nsecond block\n\nerror\nOverloaded"
        );
    }

    #[test]
    fn x146_an_unparsable_frame_is_skipped() {
        let mut bytes = stream(&[
            start(0, json!({"type": "text", "text": ""})),
            text(0, "kept"),
        ]);
        bytes.extend_from_slice(b"event: content_block_delta\ndata: {\"type\": \"content_blo\n\n");
        bytes.extend_from_slice(b": a comment frame\n\n");
        bytes.extend_from_slice(&stream(&[text(0, " too")]));
        let found = joined(&bytes);
        assert_eq!(as_text(&found), "text\nkept too");
        assert!(found.skipped, "the broken frame is reported");
        assert_eq!(reassemble(b"event: x\ndata: not json\n\n"), None);
        assert_eq!(reassemble(b""), None);
    }

    #[test]
    fn x146_crlf_frames_parse() {
        let bytes = stream(&[
            start(0, json!({"type": "text", "text": ""})),
            text(0, "a"),
            text(0, "b"),
        ])
        .iter()
        .flat_map(|&byte| {
            if byte == b'\n' {
                vec![b'\r', b'\n']
            } else {
                vec![byte]
            }
        })
        .collect::<Vec<u8>>();
        let found = joined(&bytes);
        assert_eq!(as_text(&found), "text\nab");
        assert!(!found.skipped);
    }

    fn timed(events: usize) -> (usize, Duration) {
        let mut events_list = vec![start(0, json!({"type": "text", "text": ""}))];
        events_list.extend((0..events).map(|_| text(0, "abcdefghijklmnop")));
        let bytes = stream(&events_list);
        let began = Instant::now();
        let found = joined(&bytes);
        assert_eq!(found.text.len(), "text\n".len() + events * 16);
        (bytes.len(), began.elapsed())
    }

    #[test]
    fn x146_two_mib_reassembles_in_linear_time() {
        let (size, took) = timed(20_000);
        assert!(size >= 2 * 1024 * 1024, "the stream is {size} bytes");
        assert!(took < Duration::from_secs(10), "took {took:?}");
    }
}
