//! A small, defensive HTTP/1.1 request parser and response writer.
//!
//! Limits: the request line and headers together are at most [`MAX_HEAD`] bytes, the body at
//! most [`MAX_BODY`] bytes, and only `Content-Length` bodies are understood (a
//! `Transfer-Encoding` header is refused with 411). Only `GET`, `POST`, `DELETE` and `HEAD` are
//! accepted. Paths are percent-decoded per segment and normalised: a `..` segment, an encoded
//! slash or backslash, a NUL or a control character is a 400.

use std::io::{self, Read, Write};

/// Request line plus headers.
pub const MAX_HEAD: usize = 16 * 1024;
/// Request body.
pub const MAX_BODY: usize = 1024 * 1024;

/// The methods the server accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
    Delete,
}

/// A parsed request.
#[derive(Debug)]
pub struct Request {
    pub method: Method,
    /// Decoded, normalised path segments (`/api/users/x` is `["api", "users", "x"]`).
    pub segments: Vec<String>,
    /// Decoded query pairs in order.
    pub query: Vec<(String, String)>,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// The first header with this (lower-case) name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The first query value with this key.
    pub fn query_value(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Why a request could not be read; each variant knows its status.
#[derive(Debug, PartialEq, Eq)]
pub enum HttpError {
    BadRequest(&'static str),
    Timeout,
    LengthRequired,
    BodyTooLarge,
    HeadTooLarge,
    MethodNotAllowed,
    /// The peer went away; nothing to answer.
    Closed,
}

impl HttpError {
    /// The status code and message of the answer.
    pub fn status(&self) -> (u16, &'static str) {
        match self {
            Self::BadRequest(why) => (400, why),
            Self::Timeout => (408, "the request took too long"),
            Self::LengthRequired => (411, "chunked bodies are not supported, send Content-Length"),
            Self::BodyTooLarge => (413, "the body is larger than 1 MiB"),
            Self::HeadTooLarge => (431, "the headers are larger than 16 KiB"),
            Self::MethodNotAllowed => (405, "method not allowed"),
            Self::Closed => (400, "connection closed"),
        }
    }
}

fn io_error(e: &io::Error) -> HttpError {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => HttpError::Timeout,
        _ => HttpError::Closed,
    }
}

/// Reads one request. The reader is expected to enforce the overall time limit by failing
/// with `TimedOut`.
pub fn read_request<R: Read>(reader: &mut R) -> Result<Request, HttpError> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(pos) = find_head_end(&buf) {
            break pos;
        }
        if buf.len() > MAX_HEAD {
            return Err(HttpError::HeadTooLarge);
        }
        match reader.read(&mut chunk) {
            Ok(0) => {
                return Err(if buf.is_empty() {
                    HttpError::Closed
                } else {
                    HttpError::BadRequest("the request ended early")
                });
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(&e)),
        }
    };
    if head_end > MAX_HEAD {
        return Err(HttpError::HeadTooLarge);
    }
    let head = std::str::from_utf8(&buf[..head_end])
        .map_err(|_| HttpError::BadRequest("the headers are not valid UTF-8"))?;
    let mut request = parse_head(head)?;
    let body_start = head_end + 4;
    let length = content_length(&request)?;
    let mut body: Vec<u8> = buf[body_start..].to_vec();
    if body.len() > length {
        body.truncate(length);
    }
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        match reader.read(&mut chunk[..want]) {
            Ok(0) => return Err(HttpError::BadRequest("the body ended early")),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(&e)),
        }
    }
    request.body = body;
    Ok(request)
}

/// The position of the blank line that ends the head.
fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// The validated body length; refuses chunked bodies and oversize bodies.
fn content_length(request: &Request) -> Result<usize, HttpError> {
    if request.header("transfer-encoding").is_some() {
        return Err(HttpError::LengthRequired);
    }
    let Some(value) = request.header("content-length") else {
        return Ok(0);
    };
    if value.is_empty() || value.len() > 12 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HttpError::BadRequest("invalid Content-Length"));
    }
    let length: usize = value
        .parse()
        .map_err(|_| HttpError::BadRequest("invalid Content-Length"))?;
    if length > MAX_BODY {
        return Err(HttpError::BodyTooLarge);
    }
    Ok(length)
}

/// Parses the request line and the headers (without the final blank line).
fn parse_head(head: &str) -> Result<Request, HttpError> {
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(HttpError::BadRequest("malformed request line"));
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HttpError::BadRequest("unsupported HTTP version"));
    }
    let method = match method {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "POST" => Method::Post,
        "DELETE" => Method::Delete,
        m if !m.is_empty() && m.bytes().all(|b| b.is_ascii_uppercase()) => {
            return Err(HttpError::MethodNotAllowed);
        }
        _ => return Err(HttpError::BadRequest("malformed request line")),
    };
    let (segments, query) = parse_target(target)?;
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(HttpError::BadRequest("folded headers are not allowed"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpError::BadRequest("malformed header"));
        };
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(HttpError::BadRequest("malformed header name"));
        }
        if value.bytes().any(|b| b < 0x20 && b != b'\t' || b == 0x7f) {
            return Err(HttpError::BadRequest("malformed header value"));
        }
        let name = name.to_ascii_lowercase();
        let unique = matches!(
            name.as_str(),
            "host" | "content-length" | "origin" | "x-perms"
        );
        if unique && headers.iter().any(|(n, _)| *n == name) {
            return Err(HttpError::BadRequest("a header is repeated"));
        }
        headers.push((name, value.trim().to_owned()));
    }
    Ok(Request {
        method,
        segments,
        query,
        headers,
        body: Vec::new(),
    })
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

type Target = (Vec<String>, Vec<(String, String)>);

/// Splits `/a/b?x=y` into decoded segments and query pairs.
fn parse_target(target: &str) -> Result<Target, HttpError> {
    if !target.starts_with('/') {
        return Err(HttpError::BadRequest(
            "the request target must start with /",
        ));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path.contains('#') {
        return Err(HttpError::BadRequest("malformed request target"));
    }
    let mut segments = Vec::new();
    for raw in path.split('/') {
        if raw.is_empty() {
            continue;
        }
        let segment = percent_decode(raw, false).ok_or(HttpError::BadRequest(
            "invalid percent-encoding in the path",
        ))?;
        match segment.as_str() {
            "." => continue,
            ".." => return Err(HttpError::BadRequest("path traversal is not allowed")),
            _ => {}
        }
        if segment.contains(['/', '\\', '\0']) || segment.chars().any(char::is_control) {
            return Err(HttpError::BadRequest("invalid character in the path"));
        }
        segments.push(segment);
    }
    let mut pairs = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(key, true).ok_or(HttpError::BadRequest(
            "invalid percent-encoding in the query",
        ))?;
        let value = percent_decode(value, true).ok_or(HttpError::BadRequest(
            "invalid percent-encoding in the query",
        ))?;
        pairs.push((key, value));
    }
    Ok((segments, pairs))
}

/// Decodes `%XX` escapes (and `+` as a space when `plus`); `None` for bad escapes or a result
/// that is not UTF-8.
pub fn percent_decode(text: &str, plus: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hi = hex_value(*bytes.get(i + 1)?)?;
                let lo = hex_value(*bytes.get(i + 2)?)?;
                out.push(hi << 4 | lo);
                i += 3;
            }
            b'+' if plus => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The security headers every response carries.
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'self'; \
frame-ancestors 'none'";

/// A response to write.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub extra_headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            extra_headers: Vec::new(),
            body,
        }
    }

    /// A JSON response.
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
        Self::new(status, "application/json; charset=utf-8", body)
    }

    /// `{"error": message}` with a status.
    pub fn error(status: u16, message: &str) -> Self {
        Self::json(status, &serde_json::json!({ "error": message }))
    }

    pub fn html(body: &str) -> Self {
        Self::new(200, "text/html; charset=utf-8", body.as_bytes().to_vec())
    }

    /// A redirect to a path on this server.
    pub fn redirect(location: &str) -> Self {
        let mut r = Self::new(302, "text/plain; charset=utf-8", Vec::new());
        r.extra_headers.push(("Location", location.to_owned()));
        r
    }

    pub fn with_header(mut self, name: &'static str, value: String) -> Self {
        self.extra_headers.push((name, value));
        self
    }

    /// Writes the response; with `head_only` the body is left out (for `HEAD`).
    pub fn write_to<W: Write>(&self, out: &mut W, head_only: bool) -> io::Result<()> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {}\r\n\
X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\n",
            self.status,
            reason(self.status),
            self.content_type,
            self.body.len(),
            CSP
        );
        for (name, value) in &self.extra_headers {
            // Values come from the server itself; refuse anything that could split the head.
            if value.bytes().any(|b| b == b'\r' || b == b'\n') {
                continue;
            }
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        out.write_all(head.as_bytes())?;
        if !head_only {
            out.write_all(&self.body)?;
        }
        out.flush()
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Request, HttpError> {
        read_request(&mut text.as_bytes())
    }

    #[test]
    fn parses_a_simple_get() {
        let r = parse(
            "GET /api/users?query=al%20ice&limit=5 HTTP/1.1\r\nHost: x\r\nX-Perms: 1\r\n\r\n",
        )
        .expect("parse");
        assert_eq!(r.method, Method::Get);
        assert_eq!(r.segments, vec!["api", "users"]);
        assert_eq!(r.query_value("query"), Some("al ice"));
        assert_eq!(r.query_value("limit"), Some("5"));
        assert_eq!(r.header("host"), Some("x"));
        assert_eq!(r.header("x-perms"), Some("1"));
        assert!(r.body.is_empty());
    }

    #[test]
    fn reads_a_body_by_content_length() {
        let r = parse("POST /a HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello world").expect("parse");
        assert_eq!(r.body, b"hello");
    }

    #[test]
    fn a_short_body_is_a_bad_request() {
        let r = parse("POST /a HTTP/1.1\r\nContent-Length: 10\r\n\r\nhi");
        assert!(matches!(r, Err(HttpError::BadRequest(_))));
    }

    #[test]
    fn oversize_body_is_413_before_reading_it() {
        let r = parse("POST /a HTTP/1.1\r\nContent-Length: 1048577\r\n\r\n");
        assert_eq!(r.unwrap_err(), HttpError::BodyTooLarge);
        let ok = parse("POST /a HTTP/1.1\r\nContent-Length: 1048576\r\n\r\n");
        assert!(
            matches!(ok, Err(HttpError::BadRequest(_))),
            "needs the body bytes"
        );
    }

    #[test]
    fn oversize_head_is_refused() {
        let big = format!("GET / HTTP/1.1\r\nX-A: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(parse(&big).unwrap_err(), HttpError::HeadTooLarge);
        let endless = format!("GET / HTTP/1.1\r\nX-A: {}", "a".repeat(MAX_HEAD * 2));
        assert_eq!(parse(&endless).unwrap_err(), HttpError::HeadTooLarge);
    }

    #[test]
    fn chunked_is_refused_with_411() {
        let r = parse("POST /a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n");
        assert_eq!(r.unwrap_err(), HttpError::LengthRequired);
        assert_eq!(HttpError::LengthRequired.status().0, 411);
    }

    #[test]
    fn bad_content_lengths_are_refused() {
        for v in ["-1", "abc", "", "1 2", "99999999999999"] {
            let r = parse(&format!("POST /a HTTP/1.1\r\nContent-Length: {v}\r\n\r\n"));
            assert!(r.is_err(), "{v}");
        }
        let twice = parse("POST /a HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab");
        assert!(matches!(twice, Err(HttpError::BadRequest(_))));
    }

    #[test]
    fn only_four_methods_are_accepted() {
        for m in ["PUT", "PATCH", "OPTIONS", "TRACE", "CONNECT"] {
            let r = parse(&format!("{m} / HTTP/1.1\r\n\r\n"));
            assert_eq!(r.unwrap_err(), HttpError::MethodNotAllowed, "{m}");
        }
        assert_eq!(
            parse("HEAD / HTTP/1.1\r\n\r\n").expect("head").method,
            Method::Head
        );
        assert_eq!(
            parse("DELETE /x HTTP/1.1\r\n\r\n").expect("del").method,
            Method::Delete
        );
        assert!(parse("get / HTTP/1.1\r\n\r\n").is_err());
    }

    #[test]
    fn malformed_requests_are_refused() {
        for text in [
            "GET\r\n\r\n",
            "GET / \r\n\r\n",
            "GET / HTTP/2\r\n\r\n",
            "GET x HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nbad header\r\n\r\n",
            "GET / HTTP/1.1\r\n folded: x\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
            "GET / HTTP/1.1\r\nX: a\u{1}b\r\n\r\n",
        ] {
            assert!(parse(text).is_err(), "{text:?}");
        }
        assert_eq!(parse("").unwrap_err(), HttpError::Closed);
    }

    #[test]
    fn percent_decoding_rules() {
        assert_eq!(percent_decode("a%20b", false).as_deref(), Some("a b"));
        assert_eq!(percent_decode("a+b", false).as_deref(), Some("a+b"));
        assert_eq!(percent_decode("a+b", true).as_deref(), Some("a b"));
        assert_eq!(percent_decode("%C3%A4", false).as_deref(), Some("\u{e4}"));
        assert_eq!(percent_decode("%zz", false), None);
        assert_eq!(percent_decode("%2", false), None);
        assert_eq!(percent_decode("%ff", false), None);
    }

    #[test]
    fn paths_are_normalised_and_traversal_is_refused() {
        let r = parse("GET //a/./b/ HTTP/1.1\r\n\r\n").expect("parse");
        assert_eq!(r.segments, vec!["a", "b"]);
        for target in [
            "/api/../x",
            "/%2e%2e/x",
            "/a/%2E%2E",
            "/a%2fb",
            "/a%5cb",
            "/a%00b",
            "/a%0ab",
            "/a%zz",
        ] {
            let r = parse(&format!("GET {target} HTTP/1.1\r\n\r\n"));
            assert!(matches!(r, Err(HttpError::BadRequest(_))), "{target}");
        }
    }

    #[test]
    fn responses_carry_the_security_headers() {
        let mut out = Vec::new();
        Response::error(404, "nope")
            .with_header("X-Test", "1".to_owned())
            .with_header("X-Evil", "a\r\nInjected: 1".to_owned())
            .write_to(&mut out, false)
            .expect("write");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(text.contains("Cache-Control: no-store\r\n"));
        assert!(text.contains("X-Content-Type-Options: nosniff\r\n"));
        assert!(text.contains("Content-Security-Policy: default-src 'none'"));
        assert!(text.contains("X-Test: 1\r\n"));
        assert!(!text.contains("Injected"));
        assert!(!text.to_ascii_lowercase().contains("access-control"));
        assert!(text.ends_with("{\"error\":\"nope\"}"));
    }

    #[test]
    fn head_responses_have_no_body() {
        let mut out = Vec::new();
        Response::html("<p>hi</p>")
            .write_to(&mut out, true)
            .expect("write");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.contains("Content-Length: 9\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
    }
}
