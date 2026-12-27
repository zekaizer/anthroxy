//! Which Messages stream events come before the model has generated anything.

use serde_json::Value;

/// Whether this event (its `data:` payload) carries nothing the model
/// generated: the message opening, a ping, an empty text or thinking block.
/// An event of an unknown shape counts as generated.
pub fn precedes_content(data: &str) -> bool {
    let Ok(event) = serde_json::from_str::<Value>(data) else {
        return false;
    };
    let empty = |pointer| event.pointer(pointer).and_then(Value::as_str) == Some("");
    match event.get("type").and_then(Value::as_str) {
        Some("message_start" | "ping") => true,
        Some("content_block_start") => {
            empty("/content_block/text") || empty("/content_block/thinking")
        }
        Some("content_block_delta") => empty("/delta/text") || empty("/delta/thinking"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::precedes_content;

    #[test]
    fn an_opened_message_without_text_precedes_content() {
        for data in [
            r#"{"type":"message_start","message":{"content":[]}}"#,
            r#"{"type":"ping"}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":""}}"#,
        ] {
            assert!(precedes_content(data), "{data}");
        }
    }

    #[test]
    fn generated_unknown_and_unreadable_events_do_not() {
        for data in [
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"a"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"a"}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"Read","input":{}}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":""}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#,
            r#"{"type":"error","error":{"type":"api_error","message":"m"}}"#,
            r#"{"type":"something_new"}"#,
            "not json",
        ] {
            assert!(!precedes_content(data), "{data}");
        }
    }
}
