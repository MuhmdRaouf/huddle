//! X149: the usage tracker reads the same usage, stop reason and first token however the
//! stream is cut, and copies only the unfinished lines it may need.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use huddle_router::sse::{SseUsageTracker, USAGE_BUFFER, Usage};

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.with(|count| count.set(count.get() + 1));
        BYTES.with(|bytes| bytes.set(bytes.get() + layout.size()));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNT.with(|count| count.set(count.get() + 1));
        BYTES.with(|bytes| bytes.set(bytes.get() + new_size));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What a tracker answers once a stream has gone through it.
#[derive(Debug, PartialEq)]
struct Read {
    usage: Option<Usage>,
    first_token: bool,
}

fn read(chunks: &[&[u8]]) -> Read {
    let mut tracker = SseUsageTracker::new();
    for chunk in chunks {
        tracker.feed(chunk);
    }
    Read {
        usage: tracker.usage().cloned(),
        first_token: tracker.first_token_seen(),
    }
}

fn whole(stream: &[u8]) -> Read {
    read(&[stream])
}

fn byte_by_byte(stream: &[u8]) -> Read {
    let bytes: Vec<&[u8]> = stream.chunks(1).collect();
    read(&bytes)
}

fn cut_at(stream: &[u8], at: usize) -> Read {
    let (head, tail) = stream.split_at(at);
    read(&[head, tail])
}

/// `expected_usage()` of `sse.rs`'s tests.
fn twelve_and_seventy_eight_end_turn() -> Usage {
    Usage {
        input_tokens: Some(12),
        output_tokens: Some(78),
        stop_reason: Some("end_turn".into()),
        ..Usage::default()
    }
}

fn table() -> Vec<(&'static str, String, Read)> {
    vec![
        (
            "x129 cache split (sse.rs x129)",
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"cache_creation_input_tokens\":300,\"cache_creation\":{\"ephemeral_5m_input_tokens\":100,\"ephemeral_1h_input_tokens\":200}}}}\n\n",
                "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":9}}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(Usage {
                    input_tokens: Some(5),
                    output_tokens: Some(9),
                    cache_creation_input_tokens: Some(300),
                    cache_write_1h: Some(200),
                    ..Usage::default()
                }),
                first_token: false,
            },
        ),
        (
            "l8 fixture with ping and message_stop (sse.rs l8)",
            concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":3,\"output_tokens\":1}}}\n\n",
                "data: {\"message\":{},\"type\":\"ping\"}\n\n",
                "data: {\"index\":0,\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
                "data: {\"delta\":{\"stop_reason\":\"tool_use\"},\"type\":\"message_delta\",\"usage\":{\"output_tokens\":78}}\n\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(78),
                    cache_read_input_tokens: Some(3),
                    stop_reason: Some("tool_use".into()),
                    ..Usage::default()
                }),
                first_token: true,
            },
        ),
        (
            "error event mid-stream, its usage ignored (sse.rs l8)",
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
                "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"},\"usage\":{\"output_tokens\":999}}\n\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":78}}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(twelve_and_seventy_eight_end_turn()),
                first_token: false,
            },
        ),
        (
            "CRLF line endings (sse.rs l8)",
            concat!(
                "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\r\n\r\n",
                "data: {\"type\":\"content_block_delta\"}\r\n\r\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":78}}\r\n\r\n",
            )
            .to_string(),
            Read {
                usage: Some(twelve_and_seventy_eight_end_turn()),
                first_token: true,
            },
        ),
        (
            "escaped type value and key (sse.rs l8)",
            concat!(
                "data: {\"type\":\"message\\u005fstart\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
                "data: {\"\\u0074ype\":\"content_block_delta\"}\n\n",
                "data: {\"a\\\"b\":1,\"\\u0074ype\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":78}}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(twelve_and_seventy_eight_end_turn()),
                first_token: true,
            },
        ),
        (
            "lane zero message_start with CRLF (lane_answer.rs; its fields as sent, delta last)",
            "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":0,\"output_tokens\":1}}}\r\n\r\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":9,\"input_tokens\":0}}\n\n".to_string(),
            Read {
                usage: Some(Usage {
                    input_tokens: Some(0),
                    output_tokens: Some(9),
                    ..Usage::default()
                }),
                first_token: false,
            },
        ),
        (
            "lane 12 and 78 (dispatch_history.rs t5)",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":78}}\n\n".to_string(),
            Read {
                usage: Some(Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(78),
                    ..Usage::default()
                }),
                first_token: false,
            },
        ),
        (
            "a delta whose text holds the marker bytes, type first",
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
                r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":999}}\nmessage_start"}}"#,
                "\n\n",
                "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":78}}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(78),
                    ..Usage::default()
                }),
                first_token: true,
            },
        ),
        (
            "a delta whose text holds the marker bytes, index before type",
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
                r#"data: {"index":0,"type":"content_block_delta","delta":{"type":"text_delta","text":"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":999}}\nmessage_start"}}"#,
                "\n\n",
                "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":78}}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(Usage {
                    input_tokens: Some(12),
                    output_tokens: Some(78),
                    ..Usage::default()
                }),
                first_token: true,
            },
        ),
        (
            "a message_delta with usage before type and no space after data:",
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12}}}\n\n",
                r#"data:{"usage":{"output_tokens":78},"delta":{"stop_reason":"end_turn"},"type":"message_delta"}"#,
                "\n\n",
            )
            .to_string(),
            Read {
                usage: Some(twelve_and_seventy_eight_end_turn()),
                first_token: false,
            },
        ),
        (
            "a message_start after several spaces",
            concat!(
                r#"data:   {"type":"message_start","message":{"usage":{"input_tokens":12}}}"#,
                "\n\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":78}}\n\n",
            )
            .to_string(),
            Read {
                usage: Some(twelve_and_seventy_eight_end_turn()),
                first_token: false,
            },
        ),
    ]
}

/// A `message_start`, then a `message_delta` data line longer than the cap.
fn over_the_cap() -> (Vec<u8>, usize, usize) {
    let start = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\n";
    let delta = format!(
        "data: {{\"type\":\"message_delta\",\"pad\":\"{}\",\"usage\":{{\"output_tokens\":78}}}}",
        "x".repeat(USAGE_BUFFER + 100)
    );
    let stream = format!("{start}{delta}\n\n").into_bytes();
    let line_start = start.len();
    let line_end = line_start + delta.len();
    (stream, line_start, line_end)
}

fn start_only() -> Read {
    Read {
        usage: Some(Usage {
            input_tokens: Some(12),
            output_tokens: Some(1),
            ..Usage::default()
        }),
        first_token: false,
    }
}

fn start_and_delta() -> Read {
    Read {
        usage: Some(Usage {
            input_tokens: Some(12),
            output_tokens: Some(78),
            ..Usage::default()
        }),
        first_token: false,
    }
}

#[test]
fn x149_usage_is_the_same_however_the_stream_is_cut() {
    for (name, stream, expected) in table() {
        let stream = stream.as_bytes();
        assert_eq!(whole(stream), expected, "{name}: whole");
        assert_eq!(byte_by_byte(stream), expected, "{name}: byte by byte");
        for at in 0..=stream.len() {
            assert_eq!(cut_at(stream, at), expected, "{name}: cut at {at}");
        }
    }

    let (stream, line_start, line_end) = over_the_cap();
    assert_eq!(whole(&stream), start_and_delta(), "over the cap: whole");
    assert_eq!(
        byte_by_byte(&stream),
        start_only(),
        "over the cap: byte by byte"
    );
    let last_kept = line_start + USAGE_BUFFER;
    let mut cuts: Vec<usize> = (0..=stream.len()).step_by(997).collect();
    cuts.extend([
        line_start,
        line_start + 1,
        line_start + 30,
        last_kept - 1,
        last_kept,
        last_kept + 1,
        line_end - 1,
        line_end,
        line_end + 1,
    ]);
    for at in cuts {
        // The unfinished part after the first chunk is the delta line's bytes in it.
        let unfinished = if (line_start..=line_end).contains(&at) {
            at - line_start
        } else {
            0
        };
        let expected = if unfinished > USAGE_BUFFER {
            start_only()
        } else {
            start_and_delta()
        };
        assert_eq!(cut_at(&stream, at), expected, "over the cap: cut at {at}");
    }
}

#[test]
fn x149_a_two_mib_delta_stream_allocates_a_bounded_amount() {
    let event = "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n";
    let stream = event.repeat(2 * 1024 * 1024 / event.len() + 1).into_bytes();
    let mut tracker = SseUsageTracker::new();
    COUNT.with(|count| count.set(0));
    BYTES.with(|bytes| bytes.set(0));
    for chunk in stream.chunks(8191) {
        tracker.feed(chunk);
    }
    let count = COUNT.with(Cell::get);
    let bytes = BYTES.with(Cell::get);
    println!("allocations: {count}, bytes: {bytes}");
    assert!(tracker.first_token_seen());
    assert!(count <= 6, "{count} allocations");
    assert!(bytes <= 1024, "{bytes} bytes allocated");
}
