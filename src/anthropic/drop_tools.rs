//! Tools a request carries that its model is not to be offered (ADR-0031).

use serde_json::{Map, Value};

use super::decode::{block_type, tool_change};

/// Whether the Messages request `root` offered a tool that one of `patterns`
/// (a name, or a prefix ending in `*`) matches, which is now gone: its entry
/// in `tools` and every block of a system message that adds or withdraws it.
/// A system message left with no content goes too, and a `tools` left empty
/// goes with `tool_choice`. The tool `tool_choice` names stays.
pub fn drop_tools(root: &mut Map<String, Value>, patterns: &[String]) -> bool {
    let chosen = root
        .get("tool_choice")
        .and_then(|choice| choice.get("name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let dropped = |name: &str| {
        chosen.as_deref() != Some(name) && patterns.iter().any(|pattern| matches(pattern, name))
    };
    let mut changed = false;
    if let Some(Value::Array(tools)) = root.get_mut("tools") {
        let before = tools.len();
        tools.retain(|tool| !name(tool).is_some_and(dropped));
        changed = tools.len() < before;
        if changed && tools.is_empty() {
            root.shift_remove("tools");
            root.shift_remove("tool_choice");
        }
    }
    if let Some(Value::Array(messages)) = root.get_mut("messages") {
        messages.retain_mut(|message| {
            if message.get("role").and_then(Value::as_str) != Some("system") {
                return true;
            }
            let Some(Value::Array(blocks)) = message.get_mut("content") else {
                return true;
            };
            let before = blocks.len();
            blocks.retain(|block| !changed_tool(block).is_some_and(dropped));
            if blocks.len() == before {
                return true;
            }
            changed = true;
            !blocks.is_empty()
        });
    }
    changed
}

fn matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    }
}

fn name(tool: &Value) -> Option<&str> {
    tool.get("name").and_then(Value::as_str)
}

/// The tool a system message's `block` adds or withdraws. `None` for a
/// reference to an MCP connector's tools.
fn changed_tool(block: &Value) -> Option<&str> {
    tool_change(block)?;
    let tool = block.get("tool")?;
    match block_type(tool)? {
        "tool_reference" => name(tool),
        "tool_definition" => name(tool.get("definition")?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::rewrite;
    use super::*;

    /// `body` without the tools `patterns` name; `None` when it is left as
    /// it came.
    fn without(patterns: &[&str], body: &Value) -> Option<Value> {
        let patterns: Vec<String> = patterns.iter().map(|p| (*p).to_owned()).collect();
        rewrite(
            body.to_string().as_bytes(),
            None,
            &[],
            &patterns,
            &[],
            false,
        )
        .expect("a JSON object")
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
    }

    fn tool(name: &str) -> Value {
        json!({"name": name, "input_schema": {"type": "object"}})
    }

    fn offering(names: &[&str]) -> Value {
        let tools: Vec<Value> = names.iter().map(|name| tool(name)).collect();
        json!({"model": "m", "tools": tools, "messages": [{"role": "user", "content": "hi"}]})
    }

    fn names(body: &Value) -> Vec<&str> {
        body["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect()
    }

    fn by_name(kind: &str, name: &str) -> Value {
        json!({"type": kind, "tool": {"type": "tool_reference", "name": name}})
    }

    fn by_value(name: &str) -> Value {
        json!({"type": "tool_addition", "tool": {"type": "tool_definition", "definition": tool(name)}})
    }

    /// A request whose system message after the first turn is `content`.
    fn changing(content: Value) -> Value {
        let mut body = offering(&["Read"]);
        body["messages"] = json!([
            {"role": "user", "content": "hi"},
            {"role": "system", "content": content},
            {"role": "assistant", "content": "ok"}
        ]);
        body
    }

    #[test]
    fn a_name_drops_that_tool_and_a_prefix_every_tool_it_starts() {
        let body = offering(&[
            "Read",
            "ReadMcpResource",
            "Workflow",
            "mcp__browser__click",
            "mcp__browser__",
            "mcp__browser",
            "my_mcp__browser__click",
        ]);
        let out = without(&["Read", "mcp__browser__*"], &body).unwrap();
        assert_eq!(
            names(&out),
            [
                "ReadMcpResource",
                "Workflow",
                "mcp__browser",
                "my_mcp__browser__click"
            ]
        );
        assert_eq!(
            names(&without(&["Read*"], &body).unwrap()).first(),
            Some(&"Workflow")
        );
    }

    #[test]
    fn a_name_is_matched_in_the_case_it_is_written() {
        assert_eq!(without(&["read", "WORK*"], &offering(&["Read"])), None);
    }

    #[test]
    fn everything_else_keeps_its_order_and_bytes() {
        let body = br#"{"model":"m","tools":[{"name":"Read","input_schema":{"z":1,"a":2}},{"name":"Workflow"}],"big":12345678901234567890,"tool_choice":{"type":"auto"},"messages":[{"role":"user","content":"x"}]}"#;
        let out = rewrite(body, None, &[], &["Workflow".to_owned()], &[], false)
            .unwrap()
            .expect("a tool was dropped");
        assert_eq!(
            std::str::from_utf8(&out).unwrap(),
            r#"{"model":"m","tools":[{"name":"Read","input_schema":{"z":1,"a":2}}],"big":12345678901234567890,"tool_choice":{"type":"auto"},"messages":[{"role":"user","content":"x"}]}"#
        );
    }

    #[test]
    fn a_request_with_nothing_to_drop_is_not_rewritten() {
        let mut body = changing(json!([{"type": "text", "text": "mcp__browser__click"}]));
        assert_eq!(without(&["mcp__browser__*"], &body), None);
        body["tools"] = json!([]);
        body["tool_choice"] = json!({"type": "auto"});
        assert_eq!(without(&["*"], &body), None, "an empty list came empty");
        body.as_object_mut().unwrap().remove("tools");
        assert_eq!(without(&["*"], &body), None);
    }

    #[test]
    fn a_tools_list_left_empty_goes_with_the_tool_choice() {
        let mut body = offering(&["Read", "Workflow"]);
        body["tool_choice"] = json!({"type": "any"});
        assert_eq!(
            without(&["*"], &body).unwrap(),
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]})
        );
    }

    #[test]
    fn the_tool_the_choice_names_is_kept_wherever_it_is_offered() {
        let mut body = changing(json!([
            by_name("tool_addition", "mcp__x__a"),
            by_name("tool_addition", "mcp__x__b")
        ]));
        body["tools"] = json!([tool("mcp__x__a"), tool("mcp__x__b")]);
        body["tool_choice"] = json!({"type": "tool", "name": "mcp__x__b"});
        let out = without(&["mcp__x__*"], &body).unwrap();
        assert_eq!(names(&out), ["mcp__x__b"]);
        assert_eq!(out["tool_choice"], body["tool_choice"]);
        assert_eq!(
            out["messages"][1]["content"],
            json!([by_name("tool_addition", "mcp__x__b")])
        );
    }

    #[test]
    fn changes_to_a_dropped_tool_leave_a_system_message() {
        let out = without(
            &["mcp__x__*"],
            &changing(json!([
                {"type": "text", "text": "note"},
                by_name("tool_addition", "mcp__x__a"),
                by_name("tool_removal", "mcp__x__b"),
                by_value("mcp__x__c"),
                by_name("tool_addition", "Read"),
                by_value("query")
            ])),
        )
        .unwrap();
        assert_eq!(
            out["messages"][1]["content"],
            json!([
                {"type": "text", "text": "note"},
                by_name("tool_addition", "Read"),
                by_value("query")
            ])
        );
        assert_eq!(names(&out), ["Read"]);
    }

    #[test]
    fn a_system_message_left_with_no_content_is_dropped() {
        let body = changing(json!([by_value("mcp__x__a")]));
        assert_eq!(
            without(&["mcp__x__*"], &body).unwrap()["messages"],
            json!([{"role": "user", "content": "hi"}, {"role": "assistant", "content": "ok"}])
        );
        assert_eq!(
            without(&["*"], &changing(json!([]))).unwrap()["messages"][1],
            json!({"role": "system", "content": []}),
            "one that came empty stays"
        );
    }

    #[test]
    fn calls_results_and_connector_references_stay() {
        let connector = |tool: Value| json!({"type": "tool_addition", "tool": tool});
        let mut body = changing(json!([
            connector(
                json!({"type": "mcp_tool_reference", "server_name": "x", "name": "mcp__x__a"})
            ),
            connector(json!({"type": "mcp_toolset_reference", "server_name": "mcp__x__a"})),
            connector(
                json!({"type": "tool_definition", "definition": {"type": "mcp_toolset", "mcp_server_name": "mcp__x__a"}})
            )
        ]));
        body["tools"] = json!([{"type": "mcp_toolset", "mcp_server_name": "mcp__x__a"}]);
        let history = body["messages"].as_array_mut().unwrap();
        history.extend([
            json!({"role": "assistant", "content": [
                {"type": "tool_use", "id": "t", "name": "mcp__x__a", "input": {}}
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t", "content": [
                    {"type": "tool_reference", "tool_name": "mcp__x__a"}
                ]},
                by_name("tool_addition", "mcp__x__a")
            ]}),
        ]);
        assert_eq!(without(&["*"], &body), None);
    }

    #[test]
    fn a_field_of_another_shape_is_left_for_the_backend() {
        for (tools, content) in [
            (json!("Read"), json!("mcp__x__a")),
            (json!({"name": "Read"}), json!({"name": "Read"})),
            (
                json!(["Read", null, {"name": 1}, {}]),
                json!([null, "Read", {"type": "tool_addition"}, {"type": "tool_addition", "tool": "Read"}, {"type": "tool_addition", "tool": {"type": "tool_reference"}}]),
            ),
        ] {
            let mut body = changing(content);
            body["tools"] = tools;
            body["tool_choice"] = json!("Read");
            assert_eq!(without(&["*"], &body), None, "{body}");
        }
    }
}
