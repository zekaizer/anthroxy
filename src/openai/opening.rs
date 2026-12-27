//! Which Chat Completions chunks come before the model has generated anything.

use serde_json::Value;

use super::common::{error_document, parse_object};

/// Whether this chunk (its `data:` payload) carries nothing the model
/// generated: its deltas hold a role and empty fields at most. Any other field
/// counts as generated, known to the decoder or not, and so does a payload
/// that is no chunk.
pub fn precedes_content(data: &str) -> bool {
    let Ok(root) = parse_object(data.as_bytes()) else {
        return false;
    };
    error_document(&root).is_none()
        && root
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|choices| choices.iter().all(only_opens))
}

fn only_opens(choice: &Value) -> bool {
    choice.get("finish_reason").is_none_or(Value::is_null)
        && choice
            .get("delta")
            .and_then(Value::as_object)
            .is_some_and(|delta| {
                delta
                    .iter()
                    .all(|(name, value)| name == "role" || is_empty(value))
            })
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::precedes_content;

    #[test]
    fn a_chunk_without_a_delta_worth_showing_precedes_content() {
        for data in [
            r#"{"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}"#,
            r#"{"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":null}}],"usage":{"prompt_tokens":9,"completion_tokens":0}}"#,
            r#"{"id":"c","choices":[]}"#,
            r#"{"id":"c","choices":[{"index":0,"delta":{"role":"assistant","content":null}}],"prompt_progress":{"total":1000,"processed":512}}"#,
            r#"{"id":"c","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[]}}]}"#,
        ] {
            assert!(precedes_content(data), "{data}");
        }
    }

    #[test]
    fn generated_final_and_unreadable_chunks_do_not() {
        for data in [
            r#"{"choices":[{"delta":{"content":"a"}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_content":"a"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t","function":{"name":"Read","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t","function":{"arguments":"{"}}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_content":null,"reasoning":"a"}}]}"#,
            r#"{"choices":[{"delta":{"function_call":{"name":"Read"}}}]}"#,
            r#"{"type":"content_block_delta","delta":{"text":"a"}}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            r#"{"error":{"message":"m"}}"#,
            "[DONE]",
            "not json",
        ] {
            assert!(!precedes_content(data), "{data}");
        }
    }
}
