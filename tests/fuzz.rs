//! Deterministic fuzz over everything that reads bytes the router did not
//! write: a client body, a backend's answer, a configuration file. None of it
//! may panic, whatever it is handed; what it returns is the business of the
//! tests that know the format.

use anthroxy::anthropic;
use anthroxy::body_field::BodyField;
use anthroxy::ir::Overflow;
use anthroxy::openai;
use anthroxy::sse;
use anthroxy::translate;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[(self.next() % xs.len() as u64) as usize]
    }
    fn upto(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const ATOMS: [&str; 43] = [
    "null",
    "true",
    "false",
    "0",
    "-1",
    "1e400",
    "18446744073709551616",
    "4294967296",
    "\"\"",
    "\"x\"",
    "\"\\u0000\"",
    "\"🙂\"",
    "[]",
    "{}",
    "[[]]",
    "{\"a\":1}",
    "\"model\"",
    "\"stream\"",
    "\"content\"",
    "\"tool_calls\"",
    "\"index\"",
    "\"function\"",
    "\"arguments\"",
    "\"name\"",
    "\"id\"",
    "\"usage\"",
    "\"choices\"",
    "\"delta\"",
    "\"finish_reason\"",
    "\"error\"",
    "\"message\"",
    "\"type\"",
    "\"text\"",
    "\"role\"",
    "\"tools\"",
    "\"tool_result\"",
    "\"tool_reference\"",
    "\"tool_name\"",
    "\"tool_use_id\"",
    "\"defer_loading\"",
    "\"input_schema\"",
    "\"user\"",
    "\"assistant\"",
];

const KEYS: [&str; 30] = [
    "model",
    "stream",
    "messages",
    "system",
    "content",
    "role",
    "type",
    "text",
    "tool_calls",
    "index",
    "function",
    "arguments",
    "name",
    "id",
    "usage",
    "choices",
    "delta",
    "finish_reason",
    "error",
    "prompt_tokens",
    "data",
    "object",
    "tools",
    "tool_result",
    "tool_reference",
    "tool_name",
    "tool_use_id",
    "defer_loading",
    "input_schema",
    "thread",
];

fn value(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 || rng.upto(3) == 0 {
        return (*rng.pick(&ATOMS)).to_owned();
    }
    match rng.upto(3) {
        0 => {
            let n = rng.upto(4);
            let items: Vec<String> = (0..n).map(|_| value(rng, depth - 1)).collect();
            format!("[{}]", items.join(","))
        }
        _ => {
            let n = rng.upto(5);
            let items: Vec<String> = (0..n)
                .map(|_| format!("\"{}\":{}", rng.pick(&KEYS), value(rng, depth - 1)))
                .collect();
            format!("{{{}}}", items.join(","))
        }
    }
}

/// A Messages request whose tool definitions and tool-result content are
/// random, so the paths behind a valid envelope are reached: tool_reference
/// expansion, deferred-tool filtering, tools a system message adds, tool-result
/// images and documents.
#[test]
fn the_request_decoder_survives_arbitrary_tools_and_tool_results() {
    let mut rng = Rng(0x2026_0921);
    for case in 0..5_000u32 {
        let text = format!(
            concat!(
                "{{\"model\":\"m\",\"messages\":[",
                "{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t\",\"content\":{}}}]}},",
                "{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"u\",\"content\":[{{\"type\":\"tool_reference\",\"tool_name\":{}}}]}}]}},",
                "{{\"role\":\"system\",\"content\":[{{\"type\":\"tool_{}\",\"tool\":{{\"type\":\"tool_{}\",\"name\":{},\"definition\":{}}}}}]}}",
                "],\"tools\":[{{\"name\":{},\"description\":{},\"input_schema\":{},\"defer_loading\":{}}},{}]}}"
            ),
            value(&mut rng, 3),
            rng.pick(&ATOMS),
            rng.pick(&["addition", "removal"]),
            rng.pick(&["reference", "definition"]),
            rng.pick(&ATOMS),
            value(&mut rng, 3),
            rng.pick(&ATOMS),
            value(&mut rng, 2),
            value(&mut rng, 3),
            rng.pick(&ATOMS),
            value(&mut rng, 3),
        );
        let bytes = text.as_bytes();
        let _ = anthropic::decode(bytes);
        let _ = anthropic::summarize(bytes);
        let _ = translate::request(bytes, "m", &Default::default(), &Default::default());
        let _ = anthropic::rewrite(bytes, None, &[], &["t*".into(), "user".into()], &[], false);
        let _ = case;
    }
}

#[test]
fn decoders_survive_arbitrary_documents() {
    let mut rng = Rng(0x2026_0921);
    for case in 0..20_000u32 {
        let text = value(&mut rng, 4);
        let bytes = text.as_bytes();
        let _ = anthropic::peek(bytes);
        let fields = [BodyField {
            path: vec!["a".into(), "b".into(), "c".into()],
            value: serde_json::Value::Bool(true),
        }];
        let _ = anthropic::rewrite(
            bytes,
            Some("m"),
            &["a".into(), "a.b".into()],
            &["*".into()],
            &fields,
            true,
        );
        let _ = anthropic::rewrite(bytes, None, &[], &[], &[], false);
        let _ = anthropic::summarize(bytes);
        let _ = anthropic::params(bytes);
        let _ = anthropic::decode(bytes);
        let _ = anthropic::decode_models(bytes);
        let _ = anthropic::decode_error(Some(400), bytes);
        let _ = anthropic::reword_error(bytes, anthroxy::ir::Overflow::Unmeasured { limit: None });
        let _ = anthropic::reword_error(
            bytes,
            anthroxy::ir::Overflow::Output {
                prompt: 1,
                requested: u64::MAX,
                limit: 2,
            },
        );
        let _ = openai::decode_response(bytes);
        let _ = openai::decode_models(bytes);
        let _ = openai::decode_error(Some(500), bytes);
        let _ = translate::request(bytes, "m", &Default::default(), &Default::default());
        let _ = translate::response(bytes, "m");
        let _ = translate::document_events(bytes, "m");
        let _ = translate::models(anthroxy::config::BackendKind::OpenAi, bytes);
        let _ = translate::failure(anthroxy::config::BackendKind::OpenAi, Some(400), bytes);
        let _ = anthroxy::upstream::parse_output(bytes, Some(&http::header::AUTHORIZATION));
        let mut decoder = openai::ChunkDecoder::new();
        let _ = decoder.decode(&text);
        let _ = decoder.finish();
        let mut parser = sse::Parser::new();
        let _ = parser.feed(format!("data: {text}\n\n").as_bytes());
        let _ = parser.finish();
        assert!(case < 20_000);
    }
}

/// The two model lists the intercepting listener rewrites (ADR-0023), with
/// random values where the rewrite looks.
#[test]
fn the_model_list_rewrites_survive_arbitrary_answers() {
    use anthroxy::intercept::augment::{self, Row};
    let rows = [Row {
        id: "m".to_owned(),
        name: "M".to_owned(),
        description: "d".to_owned(),
    }];
    let mut rng = Rng(0x2026_1207);
    for _ in 0..10_000u32 {
        let random = value(&mut rng, 3);
        for text in [
            random.clone(),
            format!("{{\"additional_model_options\":{random}}}"),
            format!("{{\"model_selector_config\":{random}}}"),
            format!("{{\"model_selector_config\":[{{\"id\":\"ccd\",\"models\":{random}}}]}}"),
            format!(
                "{{\"model_selector_config\":[{{\"id\":{},\"models\":[{random}]}}]}}",
                rng.pick(&ATOMS)
            ),
        ] {
            let _ = augment::bootstrap(text.as_bytes(), &rows);
            let _ = augment::app_start(text.as_bytes(), &rows);
        }
    }
}

#[test]
fn a_plain_http_head_from_a_client_is_parsed_or_refused() {
    use anthroxy::intercept::plain;
    const PIECES: [&str; 16] = [
        "GET ",
        "CONNECT ",
        "http://",
        "https://",
        "a",
        "[::1]",
        ":",
        "80",
        "99999",
        "/",
        "?q",
        "@",
        " HTTP/1.1",
        "\r\n",
        "Connection: x, y",
        "Host:",
    ];
    let mut rng = Rng(0x2026_1208);
    for _ in 0..20_000u32 {
        let head: String = (0..rng.upto(12) + 1).map(|_| *rng.pick(&PIECES)).collect();
        if let Some(forward) = plain::forward(&head) {
            assert!(
                forward.head.ends_with("Connection: close\r\n\r\n"),
                "{head:?}"
            );
            assert!(forward.target.rsplit_once(':').is_some(), "{head:?}");
        }
    }
}

#[test]
fn a_stream_of_arbitrary_frames_translates() {
    let mut rng = Rng(0x1234_5678_9abc_def0);
    for _ in 0..3_000u32 {
        let mut decoder = openai::ChunkDecoder::new();
        let mut encoder = anthropic::StreamEncoder::new("fallback");
        let mut out = String::new();
        for _ in 0..rng.upto(8) + 1 {
            let text = value(&mut rng, 3);
            if let Ok(events) = decoder.decode(&text) {
                encoder.encode_all(events, &mut out);
            }
        }
        encoder.encode_all(decoder.finish(), &mut out);
        encoder.finish(&mut out);
    }
}

#[test]
fn the_sse_parser_survives_arbitrary_bytes() {
    let mut rng = Rng(0xfeed_face);
    let alphabet: Vec<u8> = b"data:\r\n {}\"\\:,[]\xff\xfe abc".to_vec();
    for _ in 0..8_000u32 {
        let mut parser = sse::Parser::new();
        for _ in 0..rng.upto(6) + 1 {
            let len = rng.upto(40);
            let chunk: Vec<u8> = (0..len).map(|_| *rng.pick(&alphabet)).collect();
            let _ = parser.feed(&chunk);
        }
        let _ = parser.finish();
    }
}

const TOML_LINES: [&str; 27] = [
    "[server]",
    "token = \"${T}\"",
    "token = \"\"",
    "listen = \"${HOST}:${PORT}\"",
    "listen = \"1.2.3.4:99999\"",
    "max_body_bytes = 0",
    "v1_auth = \"none\"",
    "[upstream]",
    "retries = 4294967295",
    "retry_backoff = \"${D}\"",
    "retry_backoff = \"1y\"",
    "connect_timeout = \"0s\"",
    "retry_on_status = [0, 999]",
    "[backends.a]",
    "url = \"${URL}\"",
    "url = \"\"",
    "url = \"http://u:p@h/x?y#z\"",
    "proxy = \"${P}\"",
    "headers = { \"x\" = \"${V}\" }",
    "drop_headers = [\"*\", \"\", \"a*b*c\"]",
    "drop_fields = [\"\", \".\", \"a..b\", \"model\"]",
    "[[models]]",
    "id = \"${M}\"",
    "backend = \"a\"",
    "aliases = [\"\", \"${A}\"]",
    "drop_tools = [\"\", \"*\", \"a*b\"]",
    "[logging]",
];

#[test]
fn configuration_parsing_survives_arbitrary_files() {
    let mut rng = Rng(0x00c0_ffee);
    let env = |name: &str| match name {
        "T" => Some("t".to_owned()),
        "D" => Some("${D}".to_owned()),
        "URL" => Some("http://${URL}".to_owned()),
        "P" => Some(String::new()),
        _ => None,
    };
    for _ in 0..8_000u32 {
        let lines: Vec<&str> = (0..rng.upto(12) + 1)
            .map(|_| *rng.pick(&TOML_LINES))
            .collect();
        let text = lines.join("\n");
        let _ = anthroxy::config::Config::parse(&text, env);
    }
}

const PRESET_LINES: [&str; 61] = [
    "header_case = \"title\"",
    "header_case = \"Title\"",
    "header_case = true",
    "header_order = [\"authorization\", \"host\", \"Host\", \"a b\", \"\", \"host\"]",
    "header_order = [[\"accept\"]]",
    "header_order = \"accept\"",
    "http_version = \"1.1\"",
    "http_version = \"2\"",
    "http_version = 1.1",
    "reasoning_field = \"reasoning_content\"",
    "reasoning_field = \"content\"",
    "reasoning_field = [\"\"]",
    "tool_strict = false",
    "tool_strict = \"true\"",
    "tool_only_content = \"null\"",
    "tool_only_content = 0",
    "default_tool_choice = \"required\"",
    "default_tool_choice = false",
    "max_tokens_field = \"max_completion_tokens\"",
    "max_tokens_field = [\"max_tokens\"]",
    "omit_fields = [\"user\", \"a..b\", \"messages\", \"\"]",
    "omit_fields = [[\"user\"]]",
    "omit_fields = 1",
    "field_order = [\"model\", \"model\", \"a.b\", \"\"]",
    "field_order = [1.5]",
    "field_order = \"model\"",
    "mid_conversation_system = \"merge\"",
    "mid_conversation_system = \"\\u0000\"",
    "mid_conversation_system = { a = 1 }",
    "drop_headers = [\"x-stainless-*\", \"@claude-code\", \"user-agent\", \"*\", \"\"]",
    "drop_headers = [1, \"@x\"]",
    "drop_headers = \"a b\"",
    "[set_fields]",
    "model = \"m\"",
    "\"a..b\" = { c = [\"{v}\", nan, 1979-05-27] }",
    "\"extra.agent\" = \"{version} {header:x-app} {nope\"",
    "extra = {}",
    "set_fields = [\"x\"]",
    "[set_fields.messages]",
    "[variables]",
    "version = \"1.19.6\"",
    "preset = \"x\"",
    "bad-name = \"\"",
    "v = 1",
    "v = \"a\\nb\"",
    "[headers]",
    "user-agent = \"opencode/{version}\"",
    "x-session-id = \"ses_{header:x-claude-code-session-id}{v}{\"",
    "x-open = \"{header:x\"",
    "x-key = \"{header:authorization}{{v}}\"",
    "\"x y\" = \"{}\"",
    "content-length = \"1\"",
    "Content-Type = \"{header:a}\"",
    "X-A = \"{한}\"",
    "x-a = 3",
    "headers = \"x\"",
    "variables = []",
    "unknown = { a = [1] }",
    "[headers.user-agent]",
    "[[headers]]",
    "= \"",
];

#[test]
fn preset_parsing_survives_arbitrary_files() {
    let mut rng = Rng(0x0e30_1a7e);
    for _ in 0..8_000u32 {
        let lines: Vec<&str> = (0..rng.upto(10) + 1)
            .map(|_| *rng.pick(&PRESET_LINES))
            .collect();
        let _ = anthroxy::config::Preset::parse("fuzz", &lines.join("\n"));
    }
}

/// Words and numbers an overflow message is read from, and what sits between
/// them.
const OVERFLOW_WORDS: [&str; 24] = [
    "maximum",
    "context",
    "length",
    "is",
    "available",
    "size",
    "max",
    "contains",
    "at least",
    "input",
    "tokens",
    "in the messages",
    "in the completion",
    "too large",
    "request",
    "exceeds",
    "8192",
    "0",
    "18446744073709551615",
    "18446744073709551616",
    "99999999999999999999999",
    "(",
    "é",
    "",
];

#[test]
fn overflow_reading_survives_arbitrary_text() {
    let mut rng = Rng(0x0c7e_0f10);
    for _ in 0..20_000u32 {
        let words: Vec<&str> = (0..rng.upto(24))
            .map(|_| *rng.pick(&OVERFLOW_WORDS))
            .collect();
        let message = words.join(rng.pick(&[" ", "", ", ", "\u{a0}", ",", "."]));
        match anthroxy::ir::context_overflow(["context_length_exceeded"], &message) {
            Some(Overflow::Prompt { tokens, limit }) => assert!(tokens >= limit, "{message}"),
            Some(Overflow::Output {
                prompt,
                requested,
                limit,
            }) => {
                assert!(prompt < limit, "{message}");
                assert!(
                    u128::from(prompt) + u128::from(requested) > u128::from(limit),
                    "{message}"
                );
            }
            Some(Overflow::Unmeasured { .. }) | None => {}
        }
    }
}
