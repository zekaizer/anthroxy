//! Configuration hints read out of an upstream error body or an unknown model
//! name: the fixes an operator would otherwise find by reading the message and
//! the README.

use serde::Serialize;

use crate::config::client_env::AUTO_COMPACT_FLOOR;
use crate::config::{BackendKind, snippet};
use crate::ir::FailureKind;
use crate::routing::Route;
use crate::text::{cut, short};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hint {
    pub summary: String,
    /// Text to paste: a configuration fragment or an environment variable.
    pub snippet: Option<String>,
}

/// An upstream error response and the route that produced it.
#[derive(Debug, Clone, Copy)]
pub struct UpstreamFailure<'a> {
    pub backend: &'a str,
    pub kind: BackendKind,
    pub upstream_model: &'a str,
    /// The backend's configured `drop_fields`.
    pub drop_fields: &'a [String],
    /// The paths of the backend's configured `set_fields`.
    pub set_fields: &'a [String],
    pub status: u16,
    pub body: &'a str,
    /// What the backend's error body reported, as its codec read it.
    pub reported: FailureKind,
}

pub fn hints(failure: &UpstreamFailure<'_>) -> Vec<Hint> {
    let mut hints = Vec::new();
    hints.extend(set_fields_hint(failure));
    // An `openai` backend receives the router's translation, not the client's
    // fields, so dropping a field of the client request would not reach it.
    if failure.kind == BackendKind::Anthropic {
        hints.extend(drop_fields_hint(failure));
    }
    if let FailureKind::ContextExceeded(overflow) = failure.reported {
        let model = failure.upstream_model;
        hints.push(match overflow.limit() {
            Some(limit) if limit >= AUTO_COMPACT_FLOOR => Hint {
                summary: format!(
                    "the conversation outgrew the context window of `{model}`; declare it with `context_window` on the [[models]] entry that serves it, and Claude Code compacts before the backend refuses (`anthroxy env` and `anthroxy claude` pass it on)"
                ),
                snippet: Some(format!("context_window = {limit}")),
            },
            Some(limit) => Hint {
                summary: format!(
                    "the conversation outgrew the context window of `{model}`, {limit} tokens, which is below the {AUTO_COMPACT_FLOOR} tokens Claude Code takes for one model, so Claude Code compacts when the backend refuses"
                ),
                snippet: None,
            },
            None => Hint {
                summary: format!(
                    "the conversation outgrew the context window of `{model}`; if that window is {AUTO_COMPACT_FLOOR} tokens or more, declaring it with `context_window` on the [[models]] entry that serves it lets Claude Code compact before the backend refuses (`anthroxy env` and `anthroxy claude` pass it on)"
                ),
                snippet: None,
            },
        });
    }
    if failure.reported == FailureKind::ImagesRefused {
        hints.push(Hint {
            summary: format!(
                "`{}` takes no images; declare it with `images = false` on the [[models]] entry that serves it, and the router refuses them without asking the backend",
                failure.upstream_model
            ),
            snippet: Some("images = false".to_owned()),
        });
    }
    hints.extend(missing_model_hint(failure));
    if matches!(failure.status, 401 | 403) {
        hints.push(Hint {
            summary: format!(
                "backend `{}` rejected the credential; `anthroxy credential {}` shows what its source produces",
                failure.backend, failure.backend
            ),
            snippet: None,
        });
    }
    hints
}

/// The hint for a model the backend, or a server behind it, does not have.
/// `upstream_model` is at fault only when the body refuses that very name: a
/// gateway passes on the refusal of the server behind it.
fn missing_model_hint(failure: &UpstreamFailure<'_>) -> Option<Hint> {
    let backend = failure.backend;
    let compare =
        "compare upstream_model with the backend's model list (Probe, or `anthroxy check`)";
    let body = failure.body.replace("\\\"", "\"");
    let lower = body.to_ascii_lowercase();
    let summary = match missing_model(failure.status, &body) {
        Some(name) if name == failure.upstream_model => {
            format!("backend `{backend}` does not know the model `{name}`; {compare}")
        }
        Some(name) => format!(
            "a server behind backend `{backend}` does not know the model `{}`; correct what `{backend}` maps `{}` to, which is what this router asks it for",
            short(name),
            failure.upstream_model
        ),
        None if failure.status == 404
            && lower.contains("model")
            && (lower.contains("does not exist") || lower.contains("not found")) =>
        {
            format!(
                "backend `{backend}` says that a model is missing, without saying which; {compare}"
            )
        }
        None => return None,
    };
    Some(Hint {
        summary,
        snippet: None,
    })
}

/// The model an error body says is not there.
fn missing_model(status: u16, body: &str) -> Option<&str> {
    // LiteLLM, as a 400: `Invalid model name passed in model=<name>. Call ...`.
    if let Some((_, rest)) = body.split_once("Invalid model name passed in model=") {
        return rest.split(['"', ' ']).next()?.strip_suffix('.');
    }
    if status != 404 {
        return None;
    }
    // vLLM: "The model `<name>` does not exist"; Ollama: `model '<name>' not
    // found`.
    [" does not exist", " not found"]
        .into_iter()
        .flat_map(|marker| body.match_indices(marker))
        .find_map(|(at, _)| {
            let quoted = &body[..at];
            let quote = quoted.chars().next_back().filter(|c| "`'\"".contains(*c))?;
            let (before, name) = quoted[..quoted.len() - 1].rsplit_once(quote)?;
            before
                .as_bytes()
                .last_chunk()
                .is_some_and(|word: &[u8; 6]| word.eq_ignore_ascii_case(b"model "))
                .then_some(name)
        })
}

/// How to have `model`, which none of `routes` serves, served. Which model
/// takes the name is a guess unless there is only one, so only then is there a
/// fragment.
pub fn unknown_model(model: &str, routes: &[Route]) -> Hint {
    // A name that is blank, or that the message cannot show whole, is not one
    // to configure.
    if cut(model, 200) != model || model.trim().is_empty() {
        return Hint {
            summary: format!(
                "`{}` is not a model name to configure; change it in the client",
                short(model)
            ),
            snippet: None,
        };
    }
    let quoted = snippet::string(model);
    let every = "`routing.default_model` serves every unknown name";
    match routes {
        [route] => {
            let mut aliases = route.aliases.clone();
            aliases.push(model.to_owned());
            Hint {
                summary: format!(
                    "to have `{}` serve this name, add {quoted} to its `aliases`; {every}",
                    route.id
                ),
                snippet: Some(format!(
                    "# in the [[models]] entry with id = {}\naliases = {}",
                    snippet::string(&route.id),
                    snippet::string_array(&aliases)
                )),
            }
        }
        _ => Hint {
            summary: format!(
                "to have this name served, add {quoted} to `aliases` on the [[models]] entry that should take it; {every}"
            ),
            snippet: None,
        },
    }
}

/// Fields a hint names at most; an error body can list any number.
pub const MAX_REJECTED_FIELDS: usize = 16;

/// Whether `field` is one the backend's `set_fields` puts in the body: a
/// configured path, an object on the way to one, or something inside one.
/// `drop_fields` runs first, so it cannot take such a field out.
fn set_by_backend(failure: &UpstreamFailure<'_>, field: &str) -> bool {
    let inside = |outer: &str, inner: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    failure
        .set_fields
        .iter()
        .any(|path| inside(path, field) || inside(field, path))
}

fn set_fields_hint(failure: &UpstreamFailure<'_>) -> Option<Hint> {
    let mut fields: Vec<String> = Vec::new();
    for field in rejected_fields(failure.body) {
        if fields.len() == MAX_REJECTED_FIELDS {
            break;
        }
        if set_by_backend(failure, &field) && !fields.contains(&field) {
            fields.push(field);
        }
    }
    if fields.is_empty() {
        return None;
    }
    let named: Vec<String> = fields.iter().map(|f| format!("`{f}`")).collect();
    Some(Hint {
        summary: format!(
            "backend `{}` rejects the request field(s) {}, which its `set_fields` puts there; take them out of `set_fields`",
            failure.backend,
            named.join(", ")
        ),
        snippet: None,
    })
}

fn drop_fields_hint(failure: &UpstreamFailure<'_>) -> Option<Hint> {
    let mut fields: Vec<String> = Vec::new();
    for field in rejected_fields(failure.body) {
        if fields.len() == MAX_REJECTED_FIELDS {
            break;
        }
        if field != "model"
            && !failure.drop_fields.contains(&field)
            && !set_by_backend(failure, &field)
            && !fields.contains(&field)
        {
            fields.push(field);
        }
    }
    if fields.is_empty() {
        return None;
    }
    let named: Vec<String> = fields.iter().map(|f| format!("`{f}`")).collect();
    let mut all = failure.drop_fields.to_vec();
    all.extend(fields);
    Some(Hint {
        summary: format!(
            "backend `{}` rejects the request field(s) {}; drop them before forwarding",
            failure.backend,
            named.join(", ")
        ),
        snippet: Some(format!(
            "[backends.{}]\ndrop_fields = {}",
            snippet::key(failure.backend),
            snippet::string_array(&all)
        )),
    })
}

/// Dot-separated request fields an error body says the server does not
/// accept, in the order they appear. A path through an array is left out:
/// `drop_fields` cannot reach it.
fn rejected_fields(body: &str) -> Vec<String> {
    let text = body.replace("\\\"", "\"");
    let mut fields = Vec::new();
    // pydantic (vLLM and others): `extra_forbidden` with `loc` ("body", ...).
    for entry in text.split("extra_forbidden").skip(1) {
        if let Some(path) = body_loc(entry) {
            fields.push(path);
        }
    }
    // Anthropic: `<path>: Extra inputs are not permitted`.
    let marker = ": Extra inputs are not permitted";
    let mut rest = text.as_str();
    while let Some(at) = rest.find(marker) {
        let before = &rest[..at];
        let start = before
            .char_indices()
            .rev()
            .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_' || *c == '.'))
            .map_or(0, |(at, c)| at + c.len_utf8());
        fields.extend(field_path(&before[start..]));
        rest = &rest[at + marker.len()..];
    }
    // OpenAI: `Unrecognized request argument supplied: a, b`.
    if let Some(at) = text.find("Unrecognized request argument supplied: ") {
        let list = &text[at + "Unrecognized request argument supplied: ".len()..];
        let end = list
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == ',' || c == ' ')
            })
            .unwrap_or(list.len());
        fields.extend(list[..end].split(',').filter_map(|f| field_path(f.trim())));
    }
    // OpenAI: `Unknown parameter: 'name'`; serde: ``unknown field `name` ``.
    for (open, close) in [("Unknown parameter: '", '\''), ("unknown field `", '`')] {
        let mut rest = text.as_str();
        while let Some(at) = rest.find(open) {
            let tail = &rest[at + open.len()..];
            if let Some(end) = tail.find(close) {
                fields.extend(field_path(&tail[..end]));
            }
            rest = tail;
        }
    }
    fields
}

/// The path after `'body'` in the first `loc` of `entry`, quoted segments
/// only.
fn body_loc(entry: &str) -> Option<String> {
    let (quote, at) = ['\'', '"']
        .into_iter()
        .filter_map(|q| entry.find(&format!("{q}body{q}")).map(|at| (q, at)))
        .min_by_key(|(_, at)| *at)?;
    let mut rest = &entry[at + "body".len() + 2..];
    let mut segments = Vec::new();
    loop {
        rest = rest.trim_start_matches([' ', ',']);
        match rest.chars().next()? {
            ')' | ']' => break,
            c if c == quote => {
                let end = rest[1..].find(quote)?;
                segments.push(&rest[1..=end]);
                rest = &rest[end + 2..];
            }
            _ => return None,
        }
    }
    field_path(&segments.join("."))
}

/// `path` when every segment is a plain key, not an array index.
fn field_path(path: &str) -> Option<String> {
    let valid = !path.is_empty()
        && path.split('.').all(|segment| {
            !segment.is_empty()
                && !segment.chars().all(|c| c.is_ascii_digit())
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        });
    valid.then(|| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Overflow;

    fn failure<'a>(status: u16, body: &'a str, drop_fields: &'a [String]) -> UpstreamFailure<'a> {
        UpstreamFailure {
            backend: "vllm",
            kind: BackendKind::Anthropic,
            upstream_model: "Qwen/Qwen3.5-32B",
            drop_fields,
            set_fields: &[],
            status,
            body,
            reported: FailureKind::from_status(status),
        }
    }

    fn snippets(hints: &[Hint]) -> Vec<String> {
        hints.iter().filter_map(|h| h.snippet.clone()).collect()
    }

    #[test]
    fn a_vllm_extra_forbidden_field_becomes_drop_fields_merged_with_the_existing_ones() {
        let body = r#"{"object":"error","message":"[{'type': 'extra_forbidden', 'loc': ('body', 'context_management'), 'msg': 'Extra inputs are not permitted', 'input': {'edits': []}}, {'type': 'extra_forbidden', 'loc': ('body', 'metadata', 'trace'), 'msg': 'Extra inputs are not permitted'}]","type":"BadRequestError","param":null,"code":400}"#;
        let existing = vec!["metadata.user_id".to_owned()];
        let hints = hints(&failure(400, body, &existing));
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert!(hints[0].summary.contains("context_management"), "{hints:?}");
        assert_eq!(
            snippets(&hints),
            [r#"[backends.vllm]
drop_fields = ["metadata.user_id", "context_management", "metadata.trace"]"#]
        );
    }

    #[test]
    fn other_servers_name_the_field_their_own_way() {
        for body in [
            r#"{"detail":[{"type":"extra_forbidden","loc":["body","context_management"],"msg":"Extra inputs are not permitted"}]}"#,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"context_management: Extra inputs are not permitted"}}"#,
            r#"{"error":{"message":"Unrecognized request argument supplied: context_management"}}"#,
            r#"{"error":{"message":"Unknown parameter: 'context_management'."}}"#,
            "unknown field `context_management`, expected one of `model`, `messages`",
        ] {
            let hints = hints(&failure(400, body, &[]));
            assert_eq!(
                snippets(&hints),
                ["[backends.vllm]\ndrop_fields = [\"context_management\"]"],
                "{body}"
            );
        }
    }

    #[test]
    fn a_drop_fields_hint_names_at_most_sixteen_fields() {
        let body: String = (0..1000)
            .map(|i| format!("unknown field `f{i}` "))
            .collect();
        let hints = hints(&failure(400, &body, &[]));
        let snippet = hints[0].snippet.as_deref().unwrap();
        assert_eq!(snippet.matches("\"f").count(), MAX_REJECTED_FIELDS);
        assert!(hints[0].summary.len() < 400, "{}", hints[0].summary.len());
    }

    #[test]
    fn no_drop_fields_hint_for_the_model_field_an_existing_entry_or_an_openai_backend() {
        let body = r#"{"detail":[{"type":"extra_forbidden","loc":["body","model"],"msg":"Extra inputs are not permitted"}]}"#;
        assert!(hints(&failure(400, body, &[])).is_empty());

        let body = "context_management: Extra inputs are not permitted";
        let existing = vec!["context_management".to_owned()];
        assert!(hints(&failure(400, body, &existing)).is_empty());

        let mut openai = failure(400, body, &[]);
        openai.kind = BackendKind::OpenAi;
        assert!(
            hints(&openai).is_empty(),
            "the router wrote that body, not Claude Code"
        );
    }

    #[test]
    fn a_rejected_field_the_backend_sets_itself_is_not_one_to_drop() {
        let body = r#"{"detail":[{"type":"extra_forbidden","loc":["body","extraData"],"msg":"Extra inputs are not permitted"},{"type":"extra_forbidden","loc":["body","context_management"],"msg":"Extra inputs are not permitted"},{"type":"extra_forbidden","loc":["body","flags","debug"],"msg":"Extra inputs are not permitted"}]}"#;
        let set = vec!["extraData.sessionId".to_owned(), "flags".to_owned()];
        let mut failure = failure(400, body, &[]);
        failure.set_fields = &set;
        let hints = hints(&failure);
        assert_eq!(hints.len(), 2, "{hints:?}");
        assert_eq!(
            hints[0].summary,
            "backend `vllm` rejects the request field(s) `extraData`, `flags.debug`, which its `set_fields` puts there; take them out of `set_fields`"
        );
        assert_eq!(hints[0].snippet, None);
        assert_eq!(
            snippets(&hints),
            ["[backends.vllm]\ndrop_fields = [\"context_management\"]"],
            "dropping cannot remove what is set after the drop"
        );

        // The translated body carries them too, so an `openai` backend gets
        // this hint, and still none about dropping.
        failure.kind = BackendKind::OpenAi;
        let hints = super::hints(&failure);
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert!(hints[0].summary.contains("`set_fields`"), "{hints:?}");
    }

    #[test]
    fn a_context_overflow_hints_declaring_the_window_with_the_limit_it_named() {
        let mut overflow = failure(400, "request (140000 tokens) exceeds", &[]);
        for (named, limit) in [
            (
                Overflow::Prompt {
                    tokens: 140000,
                    limit: 131072,
                },
                131072,
            ),
            (
                Overflow::Output {
                    prompt: 120000,
                    requested: 20000,
                    limit: 131072,
                },
                131072,
            ),
            (
                Overflow::Unmeasured {
                    limit: Some(131072),
                },
                131072,
            ),
            (
                Overflow::Unmeasured {
                    limit: Some(100000),
                },
                100000,
            ),
        ] {
            overflow.reported = FailureKind::ContextExceeded(named);
            let hints = hints(&overflow);
            assert_eq!(
                hints,
                [Hint {
                    summary: "the conversation outgrew the context window of `Qwen/Qwen3.5-32B`; declare it with `context_window` on the [[models]] entry that serves it, and Claude Code compacts before the backend refuses (`anthroxy env` and `anthroxy claude` pass it on)".to_owned(),
                    snippet: Some(format!("context_window = {limit}")),
                }],
                "{named:?}"
            );
        }
    }

    #[test]
    fn a_window_below_what_claude_code_takes_per_model_is_not_suggested() {
        let mut overflow = failure(400, "request (60016 tokens) exceeds", &[]);
        overflow.reported = FailureKind::ContextExceeded(Overflow::Prompt {
            tokens: 60016,
            limit: 99999,
        });
        let hints = hints(&overflow);
        assert_eq!(
            hints,
            [Hint {
                summary: "the conversation outgrew the context window of `Qwen/Qwen3.5-32B`, 99999 tokens, which is below the 100000 tokens Claude Code takes for one model, so Claude Code compacts when the backend refuses".to_owned(),
                snippet: None,
            }]
        );
    }

    #[test]
    fn an_overflow_without_a_limit_hints_without_a_snippet() {
        let mut overflow = failure(400, r#"{"error":"Context size has been exceeded."}"#, &[]);
        overflow.reported = FailureKind::ContextExceeded(Overflow::Unmeasured { limit: None });
        let hints = hints(&overflow);
        assert_eq!(
            hints,
            [Hint {
                summary: "the conversation outgrew the context window of `Qwen/Qwen3.5-32B`; if that window is 100000 tokens or more, declaring it with `context_window` on the [[models]] entry that serves it lets Claude Code compact before the backend refuses (`anthroxy env` and `anthroxy claude` pass it on)".to_owned(),
                snippet: None,
            }],
            "no number to suggest"
        );

        let unread = failure(400, "maximum context length is 8192", &[]);
        assert!(
            super::hints(&unread).is_empty(),
            "the hint follows the codec's reading, not the body"
        );
    }

    #[test]
    fn a_refusal_of_images_hints_declaring_it() {
        let mut refused = failure(400, "Qwen/Qwen3.5-32B is not a multimodal model", &[]);
        assert!(
            hints(&refused).is_empty(),
            "the hint follows the codec's reading, not the body"
        );
        refused.reported = FailureKind::ImagesRefused;
        assert_eq!(
            hints(&refused),
            [Hint {
                summary: "`Qwen/Qwen3.5-32B` takes no images; declare it with `images = false` on the [[models]] entry that serves it, and the router refuses them without asking the backend".to_owned(),
                snippet: Some("images = false".to_owned()),
            }]
        );
    }

    #[test]
    fn an_unknown_upstream_model_and_a_rejected_credential() {
        let body = r#"{"object":"error","message":"The model `Qwen/Qwen3.5-32B` does not exist.","type":"NotFoundError","code":404}"#;
        let hints = hints(&failure(404, body, &[]));
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert!(hints[0].summary.contains("Qwen/Qwen3.5-32B"), "{hints:?}");

        let hints = super::hints(&failure(401, r#"{"error":"invalid api key"}"#, &[]));
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert!(
            hints[0].summary.contains("anthroxy credential vllm"),
            "{hints:?}"
        );
    }

    /// The one hint for `body`, answered by a backend `litellm` asked for
    /// `upstream_model`.
    fn model_hint(status: u16, body: &str, upstream_model: &str) -> String {
        let hints = hints(&UpstreamFailure {
            backend: "litellm",
            upstream_model,
            ..failure(status, body, &[])
        });
        assert_eq!(hints.len(), 1, "{hints:?}");
        hints[0].summary.clone()
    }

    #[test]
    fn a_model_missing_behind_the_backend_is_not_blamed_on_upstream_model() {
        // LiteLLM 1.115.1 in front of vLLM. It knows `lite-gone`, and names it
        // further on.
        let body = r#"{"type":"error","error":{"type":"not_found_error","message":"litellm.NotFoundError: NotFoundError: Hosted_vllmException - The model `no-such` does not exist. Valid aliases: qwen, lite-up.\n\nLiteLLM: model group 'lite-gone' failed with the error above and no fallback model group was found for it, so the request was not retried on another model. Fallbacks are configured for: lite-dead. Add a fallbacks entry for that model group (Router fallbacks or proxy router_settings.fallbacks) to retry on another model."}}"#;
        let summary = model_hint(404, body, "lite-gone");
        assert!(summary.contains("`no-such`"), "{summary}");
        assert!(summary.contains("behind backend `litellm`"), "{summary}");
        assert!(!summary.contains("compare upstream_model"), "{summary}");
    }

    #[test]
    fn a_model_litellm_does_not_know_is_hinted_at_whatever_the_status() {
        for body in [
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"anthropic_messages: Invalid model name passed in model=nope. Call `/v1/models` to view available models for your key.","provider_specific_fields":{"error":"anthropic_messages: Invalid model name passed in model=nope. Call `/v1/models` to view available models for your key."}}}"#,
            r#"{"error":{"message":"/chat/completions: Invalid model name passed in model=nope. Call `/v1/models` to view available models for your key.","type":"invalid_request_error","param":null,"code":"400","provider_specific_fields":{"error":"/chat/completions: Invalid model name passed in model=nope. Call `/v1/models` to view available models for your key."}}}"#,
        ] {
            let summary = model_hint(400, body, "nope");
            assert!(
                summary.contains("backend `litellm` does not know the model `nope`"),
                "{summary}"
            );
            let dotted = body.replace("model=nope", "model=Qwen/Qwen3.5-32B");
            let summary = model_hint(400, &dotted, "Qwen/Qwen3.5-32B");
            assert!(summary.contains("does not know the model `Qwen/Qwen3.5-32B`"));
        }
    }

    #[test]
    fn the_name_is_read_in_any_quotes_and_a_body_without_one_names_nothing() {
        for body in [
            r#"{"error":"model \"llama9\" not found, try pulling it first"}"#,
            r#"{"error":{"message":"model 'llama9' not found","type":"api_error"}}"#,
        ] {
            let summary = model_hint(404, body, "llama9");
            assert!(
                summary.contains("does not know the model `llama9`"),
                "{summary}"
            );
        }
        let summary = model_hint(404, r#"{"error":"model not found"}"#, "llama9");
        assert!(
            !summary.contains("llama9") && summary.contains("upstream_model"),
            "{summary}"
        );
        let long = format!("The model `{}` does not exist.", "x\n".repeat(4000));
        let summary = model_hint(404, &long, "llama9");
        assert!(summary.len() < 400 && !summary.contains('\n'), "{summary}");
    }

    #[test]
    fn a_multibyte_character_before_the_field_does_not_break_the_scan() {
        for body in [
            "\u{201c}context_management: Extra inputs are not permitted",
            "\u{fffd}context_management: Extra inputs are not permitted",
            "\u{d544}\u{b4dc} context_management: Extra inputs are not permitted",
        ] {
            let hints = hints(&failure(400, body, &[]));
            assert_eq!(
                snippets(&hints),
                ["[backends.vllm]\ndrop_fields = [\"context_management\"]"],
                "{body}"
            );
        }
        assert!(hints(&failure(400, "\u{e9}: Extra inputs are not permitted", &[])).is_empty());
    }

    #[test]
    fn an_ordinary_failure_has_no_hint() {
        assert!(hints(&failure(500, "internal error", &[])).is_empty());
        assert!(hints(&failure(429, r#"{"error":"rate limited"}"#, &[])).is_empty());
    }
}
