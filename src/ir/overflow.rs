//! A request that does not fit the model's context window, as servers word
//! it: whether a refusal says so, and what sizes its words give. The words
//! are the servers', and vLLM speaks both wire formats in them, so both codecs
//! read them here.

/// What an origin said about sizes when it refused a request for not fitting.
/// A variant exists only when the numbers show what it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// The prompt alone fills the window or is over it: the conversation has
    /// to shrink. `tokens >= limit`.
    Prompt { tokens: u64, limit: u64 },
    /// The prompt fits and what it asked to generate does not: `max_tokens`
    /// has to shrink. `prompt < limit` and `prompt + requested > limit`.
    Output {
        prompt: u64,
        requested: u64,
        limit: u64,
    },
    /// The words held no sizes that show either. `limit` is the window when
    /// they named it.
    Unmeasured { limit: Option<u64> },
}

impl Overflow {
    /// The model's window, when the origin named it.
    pub fn limit(self) -> Option<u64> {
        match self {
            Overflow::Prompt { limit, .. } | Overflow::Output { limit, .. } => Some(limit),
            Overflow::Unmeasured { limit } => limit,
        }
    }
}

/// The overflow an error's names (`error.type`, `error.code`) and message say,
/// if they say one; the sizes are read from `message`. Case and everything but
/// ASCII letters and digits are ignored when deciding whether they say one.
pub fn context_overflow<'a>(
    names: impl IntoIterator<Item = &'a str>,
    message: &str,
) -> Option<Overflow> {
    let exceeded = |text: &str| says(text, CONTEXT_EXCEEDED);
    (names.into_iter().any(exceeded) || exceeded(message)).then(|| read(message))
}

/// Text that marks a request over the model's context window in an error's
/// names or its message, one entry per way a server words it; matched by
/// [`says`].
const CONTEXT_EXCEEDED: &[&str] = &[
    "context_length_exceeded",
    "exceed_context_size",
    "exceeds the available context size",
    "maximum context length",
    "context size has been exceeded",
    "context window exceeded",
];

/// Whether `text` holds one of `wordings`. Case and everything but ASCII
/// letters and digits are ignored, on both sides.
pub(super) fn says(text: &str, wordings: &[&str]) -> bool {
    let text = squashed(text);
    wordings
        .iter()
        .any(|wording| text.contains(&squashed(wording)))
}

/// `text` lowercased, with only its ASCII letters and digits kept.
fn squashed(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Size {
    Prompt,
    Output,
    Limit,
}

/// How servers word a size, one row per wording: the lowercase words around a
/// number, `#` standing for it. A message is cut into runs of ASCII letters and
/// digits first, so spacing and punctuation between the words do not matter,
/// and neither does the order the sizes come in. Per size the rows are tried in
/// table order, and the leftmost match of the first row that matches wins.
/// Each row is a sentence the server's source writes; a wording not confirmed
/// that way gets no row, since a row that names the wrong size states a wrong
/// number to the client.
const SIZES: &[(Size, &[&str])] = &[
    // vLLM: "This model's maximum context length is 8192 tokens."
    (Size::Limit, &["maximum", "context", "length", "is", "#"]),
    // vLLM: "exceeds model's maximum context length (8192)."
    (Size::Limit, &["maximum", "context", "length", "#"]),
    // llama.cpp: "exceeds the available context size (8192 tokens)"
    (Size::Limit, &["available", "context", "size", "#"]),
    // llama.cpp: "is larger than the max context size (8192 tokens)"
    (Size::Limit, &["max", "context", "size", "#"]),
    // vLLM: "your prompt contains [at least] 9000 input tokens"
    (Size::Prompt, &["contains", "#", "input", "tokens"]),
    (
        Size::Prompt,
        &["contains", "at", "least", "#", "input", "tokens"],
    ),
    // vLLM: "your prompt fills it with 8192 input tokens"
    (
        Size::Prompt,
        &["fills", "it", "with", "#", "input", "tokens"],
    ),
    // vLLM: "your request has 9000 input tokens"
    (Size::Prompt, &["has", "#", "input", "tokens"]),
    // vLLM: "you requested 9000 tokens in the messages"
    (Size::Prompt, &["#", "tokens", "in", "the", "messages"]),
    // vLLM: "(7000 in the messages, 2000 in the completion)"
    (Size::Prompt, &["#", "in", "the", "messages"]),
    (Size::Output, &["#", "in", "the", "completion"]),
    // vLLM: "Input length (9000) exceeds"
    (Size::Prompt, &["input", "length", "#", "exceeds"]),
    // vLLM: "'max_tokens' or 'max_completion_tokens' is too large: 2000."
    (Size::Output, &["is", "too", "large", "#"]),
    // llama.cpp: "request (60016 tokens) exceeds"
    (Size::Prompt, &["request", "#", "tokens", "exceeds"]),
    // llama.cpp: "input (60016 tokens) is larger than"
    (Size::Prompt, &["input", "#", "tokens", "is", "larger"]),
];

/// What `message` says about sizes. Runs of digits joined by one `,` or `.`
/// are left out, since read apart they give two wrong sizes.
fn read(message: &str) -> Overflow {
    let runs: Vec<(usize, &str)> = message
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|run| !run.is_empty())
        .map(|run| (run.as_ptr() as usize - message.as_ptr() as usize, run))
        .collect();
    let digits = |run: &str| run.bytes().all(|b| b.is_ascii_digit());
    let mut joined = vec![false; runs.len()];
    for (i, pair) in runs.windows(2).enumerate() {
        let [(at, left), (next, right)] = pair else {
            continue;
        };
        let end = at + left.len();
        if *next == end + 1
            && matches!(message.as_bytes()[end], b',' | b'.')
            && digits(left)
            && digits(right)
        {
            joined[i] = true;
            joined[i + 1] = true;
        }
    }
    let words: Vec<Word> = runs
        .iter()
        .zip(joined)
        .filter(|(_, joined)| !joined)
        .map(|((_, run), _)| match run.parse() {
            Ok(number) => Word::Number(number),
            Err(_) => Word::Text(run.to_ascii_lowercase()),
        })
        .collect();
    let size = |wanted: Size| {
        SIZES
            .iter()
            .filter(|(size, _)| *size == wanted)
            .find_map(|(_, row)| number_at(&words, row))
    };
    match (size(Size::Prompt), size(Size::Limit)) {
        (Some(tokens), Some(limit)) if tokens >= limit => Overflow::Prompt { tokens, limit },
        (Some(prompt), Some(limit)) => match size(Size::Output) {
            Some(requested) if prompt.saturating_add(requested) > limit => Overflow::Output {
                prompt,
                requested,
                limit,
            },
            _ => Overflow::Unmeasured { limit: Some(limit) },
        },
        (_, limit) => Overflow::Unmeasured { limit },
    }
}

/// A run of ASCII letters and digits in a message. A run of digits too long
/// for `u64` is text, so it is no size.
enum Word {
    Number(u64),
    Text(String),
}

/// The number at `#` where `row` first matches `words`.
fn number_at(words: &[Word], row: &[&str]) -> Option<u64> {
    words.windows(row.len()).find_map(|window| {
        let mut number = None;
        for (word, pattern) in window.iter().zip(row) {
            match (word, *pattern) {
                (Word::Number(n), "#") => number = Some(*n),
                (Word::Text(text), pattern) if text == pattern => {}
                _ => return None,
            }
        }
        number
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One refusal per server wording: the error type the server sends it
    /// with, the sentence its source writes with numbers filled in, and what
    /// it reads as.
    const WORDINGS: &[(&str, &str, Overflow)] = &[
        // vLLM 0.6 to 0.8, `max_tokens` absent.
        (
            "BadRequestError",
            "This model's maximum context length is 8192 tokens. However, you requested 9000 tokens in the messages, Please reduce the length of the messages.",
            Overflow::Prompt {
                tokens: 9000,
                limit: 8192,
            },
        ),
        // vLLM 0.6 to 0.8, `max_tokens` present.
        (
            "BadRequestError",
            "This model's maximum context length is 32768 tokens. However, you requested 40961 tokens (40000 in the messages, 961 in the completion). Please reduce the length of the messages or completion.",
            Overflow::Prompt {
                tokens: 40000,
                limit: 32768,
            },
        ),
        (
            "BadRequestError",
            "This model's maximum context length is 32768 tokens. However, you requested 34000 tokens (30000 in the messages, 4000 in the completion). Please reduce the length of the messages or completion.",
            Overflow::Output {
                prompt: 30000,
                requested: 4000,
                limit: 32768,
            },
        ),
        // vLLM 0.10 to 0.14.
        (
            "BadRequestError",
            "This model's maximum context length is 8192 tokens. However, your request has 8192 input tokens. Please reduce the length of the input messages.",
            Overflow::Prompt {
                tokens: 8192,
                limit: 8192,
            },
        ),
        (
            "BadRequestError",
            "'max_tokens' or 'max_completion_tokens' is too large: 2000. This model's maximum context length is 8192 tokens and your request has 7000 input tokens (2000 > 8192 - 7000).",
            Overflow::Output {
                prompt: 7000,
                requested: 2000,
                limit: 8192,
            },
        ),
        // vLLM 0.15 and later, Python and Rust front ends.
        (
            "BadRequestError",
            "This model's maximum context length is 8192 tokens. However, your prompt contains 9000 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt.",
            Overflow::Prompt {
                tokens: 9000,
                limit: 8192,
            },
        ),
        (
            "BadRequestError",
            "This model's maximum context length is 8192 tokens. However, your prompt contains at least 8193 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt.",
            Overflow::Prompt {
                tokens: 8193,
                limit: 8192,
            },
        ),
        (
            "BadRequestError",
            "This model's maximum context length is 8192 tokens. However, your prompt fills it with 8192 input tokens, leaving no room for output tokens. Please reduce the length of the input prompt.",
            Overflow::Prompt {
                tokens: 8192,
                limit: 8192,
            },
        ),
        (
            "BadRequestError",
            "This model's maximum context length is 8192 tokens. However, your prompt contains 40000 characters (more than 32768 characters, which is the upper bound for 8192 input tokens). Please reduce the length of the input prompt.",
            Overflow::Unmeasured { limit: Some(8192) },
        ),
        (
            "BadRequestError",
            "Input length (9000) exceeds model's maximum context length (8192).",
            Overflow::Prompt {
                tokens: 9000,
                limit: 8192,
            },
        ),
        // llama.cpp server.
        (
            "exceed_context_size_error",
            "request (8192 tokens) exceeds the available context size (8192 tokens), try increasing it",
            Overflow::Prompt {
                tokens: 8192,
                limit: 8192,
            },
        ),
        (
            "exceed_context_size_error",
            "input (9000 tokens) is larger than the max context size (8192 tokens). skipping",
            Overflow::Prompt {
                tokens: 9000,
                limit: 8192,
            },
        ),
        // LM Studio, relaying llama.cpp's document inside its own message.
        (
            "",
            r#"Engine protocol predict request returned 400: {"error":{"code":400,"message":"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it","type":"exceed_context_size_error","n_prompt_tokens":60016,"n_ctx":8192}}"#,
            Overflow::Prompt {
                tokens: 60016,
                limit: 8192,
            },
        ),
        // LM Studio's own words.
        (
            "",
            "The context size has been exceeded.",
            Overflow::Unmeasured { limit: None },
        ),
    ];

    #[test]
    fn each_servers_wording_reads_as_the_sizes_it_gives() {
        for (name, message, expected) in WORDINGS {
            assert_eq!(
                context_overflow([*name], message),
                Some(*expected),
                "{message}"
            );
        }
    }

    #[test]
    fn a_prompt_that_fills_the_window_is_over_it() {
        assert_eq!(
            read(
                "This model's maximum context length is 4096 tokens. However, your request has 4096 input tokens."
            ),
            Overflow::Prompt {
                tokens: 4096,
                limit: 4096
            }
        );
        assert_eq!(
            read(
                "This model's maximum context length is 4096 tokens. However, your request has 4095 input tokens."
            ),
            Overflow::Unmeasured { limit: Some(4096) }
        );
    }

    #[test]
    fn sizes_that_show_no_overflow_read_as_unmeasured_with_the_limit_kept() {
        assert_eq!(
            read(
                "maximum context length is 8192 tokens; (1000 in the messages, 2000 in the completion)"
            ),
            Overflow::Unmeasured { limit: Some(8192) },
            "the output still fits"
        );
        assert_eq!(
            read("(9000 in the messages, 2000 in the completion)"),
            Overflow::Unmeasured { limit: None },
            "no window to compare with"
        );
    }

    #[test]
    fn a_size_is_found_by_the_words_around_it_in_any_order() {
        assert_eq!(
            read("(2000 in the completion, 7000 in the messages) MAXIMUM   context-length is 8192"),
            Overflow::Output {
                prompt: 7000,
                requested: 2000,
                limit: 8192
            }
        );
    }

    #[test]
    fn a_number_that_does_not_fit_u64_is_no_size() {
        assert_eq!(
            read(
                "maximum context length is 99999999999999999999 tokens; your request has 9000 input tokens"
            ),
            Overflow::Unmeasured { limit: None }
        );
        assert_eq!(
            read("maximum context length is 8192; (18446744073709551615 in the messages)"),
            Overflow::Prompt {
                tokens: u64::MAX,
                limit: 8192
            }
        );
        assert_eq!(
            read(
                "maximum context length is 8192; (10 in the messages, 18446744073709551615 in the completion)"
            ),
            Overflow::Output {
                prompt: 10,
                requested: u64::MAX,
                limit: 8192
            },
            "a sum past u64 is over any window"
        );
    }

    #[test]
    fn a_number_with_a_separator_in_it_is_no_size() {
        assert_eq!(
            read(
                "maximum context length is 131,072 tokens. However, your prompt contains 140000 input tokens"
            ),
            Overflow::Unmeasured { limit: None }
        );
        assert_eq!(
            read("maximum context length is 8192 tokens; your request has 9.000 input tokens"),
            Overflow::Unmeasured { limit: Some(8192) }
        );
        assert_eq!(
            read("maximum context length is 8192. However, your request has 9000 input tokens"),
            Overflow::Prompt {
                tokens: 9000,
                limit: 8192
            },
            "a full stop before a space ends the number"
        );
    }

    #[test]
    fn names_alone_make_an_overflow_and_so_does_the_message_alone() {
        for name in [
            "context_length_exceeded",
            "exceed_context_size_error",
            "Context_Length_Exceeded",
            "ContextLengthExceeded",
        ] {
            assert_eq!(
                context_overflow([name], "too big"),
                Some(Overflow::Unmeasured { limit: None }),
                "{name}"
            );
        }
        assert_eq!(
            context_overflow(["BadRequestError"], "Maximum Context Length is 4096"),
            Some(Overflow::Unmeasured { limit: Some(4096) })
        );
        assert_eq!(
            context_overflow(
                [],
                "litellm.ContextWindowExceededError: litellm.BadRequestError: HostedVLLMException - input too big"
            ),
            Some(Overflow::Unmeasured { limit: None })
        );
        assert_eq!(
            context_overflow(["BadRequestError"], "bad tool schema"),
            None
        );
        assert_eq!(
            context_overflow(
                ["invalid_request_error"],
                "prompt is too long: 210000 tokens > 200000 maximum"
            ),
            None,
            "the Anthropic API's own wording is not a backend's overflow"
        );
    }

    #[test]
    fn the_window_is_known_whenever_the_words_named_it() {
        assert_eq!(
            Overflow::Prompt {
                tokens: 9,
                limit: 8
            }
            .limit(),
            Some(8)
        );
        assert_eq!(
            Overflow::Output {
                prompt: 1,
                requested: 9,
                limit: 8
            }
            .limit(),
            Some(8)
        );
        assert_eq!(Overflow::Unmeasured { limit: Some(8) }.limit(), Some(8));
        assert_eq!(Overflow::Unmeasured { limit: None }.limit(), None);
    }
}
