//! BlueMap 5.30 `HttpRequestInputStream` rejections that hyper lets through. Answered before routing, like Java's
//! `HttpConnection.sendErrorStatus`: `Connection: close`, no body, no `Server` header, not in the access log.

use axum::body::Body;
use http::header::{CONNECTION, CONTENT_LENGTH, TRANSFER_ENCODING};
use http::request::Parts;
use http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode};
use hyper::ext::ReasonPhrase;

use crate::response::status_message;

/// Requests never need a body, so a declared one above this is refused unread (#828); Java allows 1 MiB.
pub(crate) const MAX_BODY: u64 = 64 * 1024;
const MAX_CONTENT_LENGTH_DIGITS: usize = 18;

/// `java.net.URI` characters besides alphanumerics, `%XX` and non-ASCII "other" characters.
const PATH_PUNCT: &[u8] = b"-_.!~*'():@&=+$,;/";
const QUERY_PUNCT: &[u8] = b"-_.!~*'():@&=+$,;/?[]";

/// The status Java 5.30 refuses this request head with, if it does.
pub(crate) fn rejection(req: &Parts) -> Option<StatusCode> {
    let method_ok = req.method.as_str().bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !method_ok || !java_uri_target(req.uri.path(), req.uri.query()) {
        return Some(StatusCode::BAD_REQUEST);
    }
    // hyper already refuses one whose last coding isn't chunked, and drops Content-Length next to it
    if joined(&req.headers, TRANSFER_ENCODING).is_some_and(|te| !te.eq_ignore_ascii_case("chunked")) {
        return Some(StatusCode::NOT_IMPLEMENTED);
    }
    let length = req.headers.get(CONTENT_LENGTH)?.as_bytes().trim_ascii();
    if length.len() > MAX_CONTENT_LENGTH_DIGITS {
        return Some(StatusCode::BAD_REQUEST);
    }
    let length: u64 = std::str::from_utf8(length).ok()?.parse().ok()?;
    (length > MAX_BODY).then_some(StatusCode::PAYLOAD_TOO_LARGE)
}

pub(crate) fn reject(status: StatusCode) -> Response<Body> {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = status;
    res.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
    let message = status_message(status);
    if status.canonical_reason() != Some(message) {
        res.extensions_mut().insert(ReasonPhrase::from_static(message.as_bytes()));
    }
    res
}

/// Whether `URI.create` accepts this origin-form path and query, and `HttpRequest.validatePath` the path.
pub(crate) fn java_uri_target(path: &str, query: Option<&str>) -> bool {
    path.starts_with('/') && java_uri_chars(path, PATH_PUNCT) && query.is_none_or(|q| java_uri_chars(q, QUERY_PUNCT))
}

fn java_uri_chars(s: &str, punct: &[u8]) -> bool {
    let bytes = s.as_bytes();
    s.char_indices().all(|(i, c)| match c {
        '%' => bytes.get(i + 1..i + 3).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)),
        c if c.is_ascii() => c.is_ascii_alphanumeric() || punct.contains(&(c as u8)),
        // Java's isSpaceChar is White_Space minus the controls
        c => !c.is_control() && !c.is_whitespace(),
    })
}

/// `HttpHeaderCarrier.addHeader`: the non-empty lines of a header joined with `,`; `None` when absent.
pub(crate) fn joined(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    let mut values = headers.get_all(name).iter().peekable();
    values.peek()?;
    let lines: Vec<_> = values.map(|v| String::from_utf8_lossy(v.as_bytes())).filter(|v| !v.is_empty()).collect();
    Some(lines.join(","))
}
