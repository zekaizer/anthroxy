//! Images on their way to a model that takes none (ADR-0026).

use serde::Deserialize;
use serde_json::Value;

/// What every image block's `type` puts in the body.
const IMAGE: &str = "\"image\"";

#[derive(Deserialize)]
struct Body {
    messages: Vec<Value>,
}

/// Whether a Messages request holds an image block, in a message or inside a
/// tool result. A body that does not read as one holds none.
pub fn carries_image(body: &[u8]) -> bool {
    // Parsing is paid only when the body holds the text at all.
    std::str::from_utf8(body).is_ok_and(|text| text.contains(IMAGE))
        && serde_json::from_slice::<Body>(body)
            .is_ok_and(|body| body.messages.iter().any(holds_image))
}

/// Whether the `content` of a message or a tool result has an image in it.
fn holds_image(holder: &Value) -> bool {
    let Some(Value::Array(blocks)) = holder.get("content") else {
        return false;
    };
    blocks
        .iter()
        .any(|block| match block.get("type").and_then(Value::as_str) {
            Some("image") => true,
            Some("tool_result") => holds_image(block),
            _ => false,
        })
}

/// The first Claude Code that knows the API's own refusal of images.
const KNOWS_THE_REFUSAL: (u64, u64, u64) = (2, 1, 354);

/// Longest model name Claude Code reads in that refusal.
const MAX_NAME_CHARS: usize = 200;

/// The message that makes Claude Code take the images out of the conversation
/// and send the request again. `model` is the name the client sent and
/// `user_agent` its `User-Agent`. Claude Code matches the whole message, so
/// nothing may be added to it.
pub fn images_refused(model: &str, user_agent: Option<&str>) -> String {
    let known = user_agent
        .and_then(claude_code_version)
        .is_some_and(|version| version >= KNOWS_THE_REFUSAL);
    let fits = model.chars().count() <= MAX_NAME_CHARS
        && !model.contains(|c: char| c.is_whitespace() || c == '\'');
    if known && fits {
        format!("{model} does not support image input.")
    } else {
        "Could not process image".to_owned()
    }
}

/// The version in `claude-cli/2.1.354 (external, cli)`.
fn claude_code_version(user_agent: &str) -> Option<(u64, u64, u64)> {
    let mut numbers = user_agent
        .strip_prefix("claude-cli/")?
        .split(|c: char| !c.is_ascii_digit())
        .map(|digits| digits.parse().ok());
    Some((numbers.next()??, numbers.next()??, numbers.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn holds(content: Value) -> bool {
        let body = json!({"model": "m", "messages": [
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": content}
        ]});
        carries_image(body.to_string().as_bytes())
    }

    fn image() -> Value {
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}})
    }

    #[test]
    fn an_image_is_found_beside_text_and_inside_a_tool_result() {
        assert!(holds(json!([{"type": "text", "text": "look"}, image()])));
        assert!(holds(json!([
            {"type": "tool_result", "tool_use_id": "t", "content": [{"type": "text", "text": "a"}, image()]}
        ])));
    }

    #[test]
    fn text_that_mentions_an_image_is_not_one() {
        assert!(!holds(json!("{\"type\": \"image\"}")));
        assert!(!holds(json!([
            {"type": "text", "text": "\"image\""},
            {"type": "tool_use", "id": "t", "name": "Draw", "input": {"type": "image"}},
            {"type": "tool_result", "tool_use_id": "t", "content": "\"image\""}
        ])));
    }

    #[test]
    fn a_body_of_another_shape_holds_no_image() {
        for body in [
            "",
            "{\"type\": \"image\"",
            "{\"messages\": \"image\"}",
            "{\"messages\": [{\"content\": {\"type\": \"image\"}}]}",
            "[\"image\"]",
        ] {
            assert!(!carries_image(body.as_bytes()), "{body}");
        }
    }

    #[test]
    fn a_client_that_knows_the_models_refusal_gets_it() {
        for agent in [
            "claude-cli/2.1.354 (external, cli)",
            "claude-cli/2.1.1000 (external, sdk-cli)",
            "claude-cli/2.2.0 (external, cli)",
            "claude-cli/3.0.0",
        ] {
            assert_eq!(
                images_refused("org/local-model", Some(agent)),
                "org/local-model does not support image input.",
                "{agent}"
            );
        }
    }

    #[test]
    fn an_earlier_or_unknown_client_gets_the_older_sentence() {
        for agent in [
            Some("claude-cli/2.1.353 (external, cli)"),
            Some("claude-cli/1.9.999"),
            Some("claude-cli/2.1 (external, cli)"),
            Some("claude-cli/next"),
            Some("curl/8.5.0"),
            None,
        ] {
            assert_eq!(
                images_refused("local-model", agent),
                "Could not process image",
                "{agent:?}"
            );
        }
    }

    #[test]
    fn a_name_the_sentence_cannot_hold_gets_the_older_sentence() {
        let agent = Some("claude-cli/2.1.357 (external, cli)");
        for name in ["local model", "it's", &"m".repeat(201)] {
            assert_eq!(images_refused(name, agent), "Could not process image");
        }
        let longest = "m".repeat(200);
        assert_eq!(
            images_refused(&longest, agent),
            format!("{longest} does not support image input.")
        );
    }
}
