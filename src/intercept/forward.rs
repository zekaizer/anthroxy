//! Relaying an intercepted request to its host as it came, and the answer
//! back, optionally rewriting a JSON answer on the way.

use axum::body::Body;
use axum::response::Response;
use bytes::Bytes;
use http::header::{
    ACCEPT_ENCODING, CONNECTION, CONTENT_LENGTH, ETAG, HOST, HeaderMap, HeaderName,
    IF_MODIFIED_SINCE, IF_NONE_MATCH, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION, TE, TRAILER,
    TRANSFER_ENCODING, UPGRADE,
};
use http::request::Parts;
use http::{HeaderValue, StatusCode};

use crate::server::RouterError;

/// Largest answer read whole to be rewritten.
const MAX_REWRITTEN_BYTES: usize = 16 * 1024 * 1024;

/// Rewrites a 200 answer's body; `None` passes it unchanged.
pub type Rewrite = Box<dyn FnOnce(&[u8]) -> Option<Vec<u8>> + Send>;

/// Sends the request in `parts` with `body` to `origin` (`scheme://host[:port]`)
/// through `client`. With `rewrite`, the request asks for an unencoded,
/// unconditional answer so a 200 can be read and rewritten. `host` names the
/// intercepted host in an error.
pub async fn send(
    client: &reqwest::Client,
    host: &str,
    origin: &str,
    parts: Parts,
    body: Bytes,
    rewrite: Option<Rewrite>,
) -> Result<Response, RouterError> {
    let failed = |detail: String| RouterError::Forward {
        host: host.to_owned(),
        detail,
    };
    let target = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    let mut headers = relayed(&parts.headers);
    headers.remove(HOST);
    headers.remove(CONTENT_LENGTH);
    if rewrite.is_some() {
        headers.remove(IF_NONE_MATCH);
        headers.remove(IF_MODIFIED_SINCE);
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    }
    let mut request = client
        .request(parts.method, format!("{origin}{target}"))
        .headers(headers);
    let has_body =
        parts.headers.contains_key(CONTENT_LENGTH) || parts.headers.contains_key(TRANSFER_ENCODING);
    if has_body {
        request = request.body(body);
    }
    let upstream = request
        .send()
        .await
        .map_err(|error| failed(crate::upstream::describe(&error)))?;
    let status = upstream.status();
    let mut headers = relayed(upstream.headers());
    let rewrite = rewrite.filter(|_| status == StatusCode::OK);
    let body = match rewrite {
        None => Body::from_stream(upstream.bytes_stream()),
        Some(rewrite) => {
            let received = read_whole(upstream)
                .await
                .map_err(|error| failed(crate::upstream::describe(&error)))?
                .ok_or_else(|| failed(format!("answer larger than {MAX_REWRITTEN_BYTES} bytes")))?;
            match rewrite(&received) {
                Some(rewritten) => {
                    headers.remove(CONTENT_LENGTH);
                    headers.remove(ETAG);
                    Body::from(rewritten)
                }
                None => Body::from(received),
            }
        }
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    Ok(response)
}

/// `None` once the body outgrows [`MAX_REWRITTEN_BYTES`].
async fn read_whole(mut upstream: reqwest::Response) -> Result<Option<Bytes>, reqwest::Error> {
    let mut whole = Vec::new();
    while let Some(chunk) = upstream.chunk().await? {
        if whole.len() + chunk.len() > MAX_REWRITTEN_BYTES {
            return Ok(None);
        }
        whole.extend_from_slice(&chunk);
    }
    Ok(Some(whole.into()))
}

/// `headers` without those that describe one hop rather than the message,
/// and without whatever `Connection` names.
fn relayed(headers: &HeaderMap) -> HeaderMap {
    static KEEP_ALIVE: HeaderName = HeaderName::from_static("keep-alive");
    static PROXY_CONNECTION: HeaderName = HeaderName::from_static("proxy-connection");
    let named: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    let mut out = headers.clone();
    for name in [
        &CONNECTION,
        &KEEP_ALIVE,
        &PROXY_CONNECTION,
        &PROXY_AUTHENTICATE,
        &PROXY_AUTHORIZATION,
        &TE,
        &TRAILER,
        &TRANSFER_ENCODING,
        &UPGRADE,
    ] {
        out.remove(name);
    }
    for name in named {
        out.remove(name.as_str());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hop_headers_and_those_connection_names_are_not_relayed() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("connection", "keep-alive, x-hop"),
            ("x-hop", "1"),
            ("keep-alive", "timeout=5"),
            ("proxy-authorization", "Basic x"),
            ("transfer-encoding", "chunked"),
            ("authorization", "Bearer kept"),
            ("anthropic-beta", "kept"),
        ] {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        let out = relayed(&headers);
        let mut names: Vec<&str> = out.keys().map(HeaderName::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["anthropic-beta", "authorization"]);
    }
}
