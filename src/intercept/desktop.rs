//! The PowerShell script that points the Claude desktop app on a Windows
//! machine at the intercepting listener, and takes that back.

use std::fmt::Write;
use std::net::SocketAddr;

use tokio_rustls::rustls::pki_types::CertificateDer;

use crate::config::Config;
use crate::config::client_env::{compact_windows, proxy_url};

/// The name the script is saved under.
pub const FILE_NAME: &str = "anthroxy-desktop.ps1";

const TEMPLATE: &str = include_str!("desktop.ps1");
/// The line of [`TEMPLATE`] the configuration's values take the place of.
const VALUES: &str = "# <values>\n";

/// The script for the listener at `listen`, whose CA is `ca`. `host` is the
/// name the Windows machine reaches it by, derived from `listen` when `None`.
/// ASCII only: Windows PowerShell reads a file without a byte order mark in
/// the machine's ANSI code page.
pub fn script(
    config: &Config,
    listen: SocketAddr,
    host: Option<&str>,
    ca: &CertificateDer<'_>,
) -> String {
    let (head, tail) = TEMPLATE.split_once(VALUES).expect("the values line");
    let ca: String = ca.iter().map(|byte| format!("{byte:02x}")).collect();
    let windows: String = compact_windows(config)
        .iter()
        .map(|(model, window)| {
            format!("    @{{ Model = {}; Window = {window} }}\n", literal(model))
        })
        .collect();
    format!(
        "{head}$ProxyUrl = {}\n$CaHex = '{ca}'\n$ModelWindows = @(\n{windows})\n{tail}",
        literal(&proxy_url(listen, host))
    )
}

/// `value` as a PowerShell expression in printable ASCII: single quotes make
/// all of that literal but the quote, which is doubled. Every other UTF-16
/// unit stands outside them as `[char]0xNNNN` - PowerShell ends a string at
/// U+2018 to U+201B too.
fn literal(value: &str) -> String {
    let mut out = String::from("'");
    for unit in value.encode_utf16() {
        match u8::try_from(unit) {
            Ok(b'\'') => out.push_str("''"),
            Ok(byte @ b' '..=b'~') => out.push(char::from(byte)),
            _ => write!(out, "' + [char]0x{unit:04X} + '").expect("a String takes any write"),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CA: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 0xff];

    fn config(models: &str) -> Config {
        Config::parse(
            &format!("[server]\ntoken = \"router-secret\"\n[backends.a]\nurl = \"http://a\"\n{models}\n[intercept]\n"),
            |_| None,
        )
        .unwrap()
    }

    /// A `[[models]]` table; the id is written as a TOML string.
    fn model(id: &str, rest: &str) -> String {
        format!(
            "[[models]]\nid = {}\nbackend = \"a\"\n{rest}\n",
            toml::Value::String(id.to_owned())
        )
    }

    fn render(config: &Config, listen: &str, host: Option<&str>) -> String {
        script(
            config,
            listen.parse().unwrap(),
            host,
            &CertificateDer::from(CA),
        )
    }

    /// The string a literal of the script stands for: quoted runs with `''`
    /// for a quote, and `[char]0xNNNN`, joined by ` + `. Panics on anything
    /// else, so text that left its quotes is found.
    fn read_literal(literal: &str) -> String {
        let mut units = Vec::new();
        let mut rest = literal;
        loop {
            if let Some(hex) = rest.strip_prefix("[char]0x") {
                units.push(u16::from_str_radix(&hex[..4], 16).unwrap());
                rest = &hex[4..];
            } else {
                rest = rest
                    .strip_prefix('\'')
                    .unwrap_or_else(|| panic!("no quote at `{rest}` of `{literal}`"));
                loop {
                    let end = rest.find('\'').expect("a closing quote");
                    units.extend(rest[..end].encode_utf16());
                    rest = &rest[end + 1..];
                    match rest.strip_prefix('\'') {
                        Some(more) => {
                            units.push(u16::from(b'\''));
                            rest = more;
                        }
                        None => break,
                    }
                }
            }
            if rest.is_empty() {
                return String::from_utf16(&units).unwrap();
            }
            rest = rest
                .strip_prefix(" + ")
                .unwrap_or_else(|| panic!("`{rest}` follows the literal in `{literal}`"));
        }
    }

    /// `$name = <literal>` of the script, read.
    fn value(script: &str, name: &str) -> String {
        let assignment = format!("${name} = ");
        let line = script
            .lines()
            .find_map(|line| line.strip_prefix(&assignment))
            .unwrap_or_else(|| panic!("no ${name} in {script}"));
        read_literal(line)
    }

    /// The rows of `$ModelWindows`, read.
    fn windows(script: &str) -> Vec<(String, u64)> {
        let (_, rows) = script
            .split_once("$ModelWindows = @(\n")
            .unwrap_or_else(|| panic!("no $ModelWindows in {script}"));
        rows.lines()
            .take_while(|line| *line != ")")
            .map(|line| {
                let row = line
                    .strip_prefix("    @{ Model = ")
                    .and_then(|row| row.strip_suffix(" }"))
                    .unwrap_or_else(|| panic!("not a row: {line}"));
                let (model, window) = row.rsplit_once("; Window = ").unwrap();
                (read_literal(model), window.parse().unwrap())
            })
            .collect()
    }

    /// Text that ends a PowerShell string, or the line it is on, when it is
    /// not quoted. PowerShell takes U+2018 to U+201B for a single quote too.
    const HOSTILE: [&str; 9] = [
        "it's",
        "'; Remove-Item C:\\ -Recurse; '",
        "\u{2019}; calc; \u{2018}",
        "\u{201a}\u{201b}",
        "$(calc) `n \"$env:PATH\" #",
        "a\r\nb\nc",
        "\u{ac00}\u{b098} \u{1f600}",
        "# <values>",
        "\"@\n'@\n",
    ];

    #[test]
    fn the_script_carries_the_proxy_the_ca_and_every_declared_window() {
        let models = model(
            "local",
            "aliases = [\"claude-haiku-4-5\"]\ncontext_window = 262144",
        ) + &model("small", "context_window = 32768")
            + &model("bare", "");
        let script = render(&config(&models), "127.0.0.1:8788", None);
        assert_eq!(value(&script, "ProxyUrl"), "http://127.0.0.1:8788");
        assert_eq!(value(&script, "CaHex"), "3082010aff");
        assert_eq!(
            windows(&script),
            [
                ("local".to_owned(), 262144),
                ("claude-haiku-4-5".to_owned(), 262144)
            ]
        );
        assert!(!script.contains("router-secret"), "{script}");
    }

    #[test]
    fn without_a_declared_window_the_table_is_empty() {
        let script = render(&config(&model("bare", "")), "127.0.0.1:8788", None);
        assert_eq!(windows(&script), []);
    }

    #[test]
    fn the_proxy_is_the_host_named_or_the_one_the_listener_binds() {
        let config = config(&model("m", ""));
        let proxy = |listen, host| value(&render(&config, listen, host), "ProxyUrl");
        assert_eq!(proxy("0.0.0.0:8788", None), "http://localhost:8788");
        assert_eq!(proxy("192.168.1.21:9", None), "http://192.168.1.21:9");
        assert_eq!(
            proxy("0.0.0.0:8788", Some("dev.lan")),
            "http://dev.lan:8788"
        );
        assert_eq!(proxy("[::]:8788", Some("fd00::1")), "http://[fd00::1]:8788");
    }

    /// A model with `text` for its alias, which may hold a line break; an id
    /// may not.
    fn aliased(text: &str) -> String {
        let alias = toml::Value::String(text.to_owned());
        model(
            "m",
            &format!("aliases = [{alias}]\ncontext_window = 262144"),
        )
    }

    #[test]
    fn no_configured_value_leaves_its_literal() {
        for text in HOSTILE {
            let script = render(&config(&aliased(text)), "127.0.0.1:8788", Some(text));
            assert_eq!(windows(&script)[1], (text.to_owned(), 262144), "{text:?}");
            assert_eq!(
                value(&script, "ProxyUrl"),
                format!("http://{text}:8788"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn the_script_is_ascii_whatever_the_configuration_holds() {
        for text in HOSTILE {
            let script = render(&config(&aliased(text)), "127.0.0.1:8788", Some(text));
            assert!(script.is_ascii(), "{text:?}");
        }
    }
}
