//! A plain-HTTP request sent to the listener in absolute form
//! (`GET http://host/path HTTP/1.1`), rewritten for its host.

/// Where an absolute-form request goes and the head to send there.
#[derive(Debug, PartialEq, Eq)]
pub struct Forward {
    /// `host:port`, port 80 when the URL names none.
    pub target: String,
    /// The request line in origin form, the client's headers without the
    /// proxy's hop-by-hop ones, `Connection: close`, and the blank line.
    pub head: String,
}

/// The forward for `head`; `None` when it is not an absolute-form `http://`
/// request.
pub fn forward(head: &str) -> Option<Forward> {
    let mut lines = head.split("\r\n");
    let mut words = lines.next()?.split(' ');
    let (method, url, version) = match (words.next(), words.next(), words.next(), words.next()) {
        (Some(method), Some(url), Some(version), None)
            if method != "CONNECT" && version.starts_with("HTTP/1.") =>
        {
            (method, url, version)
        }
        _ => return None,
    };
    let rest = url
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
        .map(|_| &url[7..])?;
    let (authority, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let target = match authority.rsplit_once(':') {
        Some((_, port)) if !authority.ends_with(']') => {
            port.parse::<u16>().ok()?;
            authority.to_owned()
        }
        _ => format!("{authority}:80"),
    };
    let path = match path.strip_prefix('?') {
        Some(query) => format!("/?{query}"),
        None if path.is_empty() => "/".to_owned(),
        None => path.to_owned(),
    };

    let headers: Vec<(&str, &str)> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .collect();
    let mut dropped = vec![
        "connection".to_owned(),
        "proxy-connection".to_owned(),
        "proxy-authorization".to_owned(),
        "keep-alive".to_owned(),
    ];
    for (_, value) in headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
    {
        dropped.extend(
            value
                .split(',')
                .map(|token| token.trim().to_ascii_lowercase()),
        );
    }
    // The URL's authority replaces any Host - RFC 9112 section 3.2.2.
    let host = format!("Host: {authority}\r\n");
    let mut out = format!("{method} {path} {version}\r\n");
    let mut host_written = false;
    for (name, value) in &headers {
        if name.eq_ignore_ascii_case("host") {
            if !host_written {
                out.push_str(&host);
                host_written = true;
            }
        } else if !dropped.contains(&name.to_ascii_lowercase()) {
            out.push_str(&format!("{name}:{value}\r\n"));
        }
    }
    if !host_written {
        out.push_str(&host);
    }
    out.push_str("Connection: close\r\n\r\n");
    Some(Forward { target, head: out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_line_goes_to_origin_form_and_the_hop_headers_go() {
        let head = "GET http://example.com:8080/a?b=1 HTTP/1.1\r\n\
                    Host: example.com:8080\r\n\
                    Proxy-Connection: keep-alive\r\n\
                    Proxy-Authorization: Basic eA==\r\n\
                    Connection: keep-alive, X-Trace\r\n\
                    X-Trace: 1\r\n\
                    Keep-Alive: timeout=5\r\n\
                    Accept: */*\r\n\r\n";
        assert_eq!(
            forward(head),
            Some(Forward {
                target: "example.com:8080".into(),
                head: "GET /a?b=1 HTTP/1.1\r\nHost: example.com:8080\r\nAccept: */*\r\n\
                       Connection: close\r\n\r\n"
                    .into(),
            })
        );
    }

    #[test]
    fn port_80_and_the_root_path_are_the_defaults_and_a_missing_host_is_added() {
        assert_eq!(
            forward("POST http://example.com HTTP/1.0\r\nContent-Length: 2\r\n\r\n"),
            Some(Forward {
                target: "example.com:80".into(),
                head: "POST / HTTP/1.0\r\nContent-Length: 2\r\nHost: example.com\r\n\
                       Connection: close\r\n\r\n"
                    .into(),
            })
        );
        assert_eq!(
            forward("GET http://[::1]:81?q HTTP/1.1\r\nHost: [::1]:81\r\n\r\n")
                .map(|f| (f.target, f.head.lines().next().map(str::to_owned))),
            Some(("[::1]:81".into(), Some("GET /?q HTTP/1.1".into())))
        );
    }

    #[test]
    fn the_scheme_is_matched_whatever_its_case() {
        assert_eq!(
            forward("GET HTTP://a/x HTTP/1.1\r\n\r\n").map(|f| f.target),
            Some("a:80".into())
        );
    }

    #[test]
    fn the_host_header_is_the_url_authority_in_its_place() {
        assert_eq!(
            forward("GET http://a:81/ HTTP/1.1\r\nX-First: 1\r\nhost: b\r\nAccept: x\r\n\r\n")
                .map(|f| f.head),
            Some("GET / HTTP/1.1\r\nX-First: 1\r\nHost: a:81\r\nAccept: x\r\nConnection: close\r\n\r\n".into())
        );
    }

    #[test]
    fn a_bracketed_host_without_a_port_gets_port_80() {
        assert_eq!(
            forward("GET http://[::1]/ HTTP/1.1\r\n\r\n").map(|f| f.target),
            Some("[::1]:80".into())
        );
    }

    #[test]
    fn anything_but_an_absolute_http_url_is_not_forwarded() {
        for head in [
            "GET / HTTP/1.1\r\nHost: a\r\n\r\n",
            "GET https://a/ HTTP/1.1\r\n\r\n",
            "GET http://user@a/ HTTP/1.1\r\n\r\n",
            "GET http:///x HTTP/1.1\r\n\r\n",
            "GET http://a:99999/ HTTP/1.1\r\n\r\n",
            "GET http://a/ HTTP/2\r\n\r\n",
            "CONNECT a:443 HTTP/1.1\r\n\r\n",
        ] {
            assert_eq!(forward(head), None, "{head:?}");
        }
    }
}
