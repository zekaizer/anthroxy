//! Text on its way into a message, a log line or a list: kept to one line, and
//! cut, so what someone outside the router chose cannot be echoed back at its
//! own length.

/// A name the router did not choose — a model id, a request path, a method.
pub fn short(name: &str) -> String {
    cut(name, 64)
}

/// `text` escaped and cut to `max` characters, with an ellipsis when it was
/// cut. `max` counts escaped characters, so the result is never longer.
pub fn cut(text: &str, max: usize) -> String {
    let escaped: Vec<char> = text.escape_debug().take(max + 1).collect();
    match escaped.len() > max {
        true => escaped[..max].iter().collect::<String>() + "…",
        false => escaped.iter().collect(),
    }
}

/// The words of `text` a space apart, cut to `max` characters with an ellipsis
/// when there were more. Unlike [`cut`] it escapes nothing, for text that is
/// read rather than told apart.
pub fn one_line(text: &str, max: usize) -> String {
    let mut line = String::new();
    // A pasted prompt can be megabytes; only the words before the cut are
    // ever built.
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if let Some((cut, _)) = line.char_indices().nth(max) {
            line.truncate(cut);
            line.push('…');
            return line;
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_break_cannot_survive() {
        assert_eq!(cut("one\ntwo\ttab", 64), "one\\ntwo\\ttab");
        assert_eq!(cut("plain", 64), "plain");
    }

    #[test]
    fn what_is_too_long_ends_in_an_ellipsis() {
        assert_eq!(cut("abcdef", 3), "abc…");
        assert_eq!(cut("abc", 3), "abc", "exactly the limit is not cut");
        assert_eq!(short(&"m".repeat(100)).chars().count(), 65);
    }
}
