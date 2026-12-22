//! The HTTPS client for the hosted bytebin service of LuckPerms.
//!
//! The rest of the module talks to the [`Bytebin`] trait, so tests use a fake. The real client
//! blocks and must only be called from a background thread.

use std::sync::Arc;
use std::time::Duration;

use super::LpError;

/// The most bytes a download may have.
pub const MAX_DOWNLOAD: usize = 1024 * 1024;
/// The timeout of one request.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The User-Agent LuckPerms itself uses for the editor.
const USER_AGENT: &str = "luckperms/editor";

/// The two calls of the one-shot flow.
pub trait Bytebin: Send + Sync {
    /// Posts a gzipped JSON document and returns its key.
    fn upload(&self, gzipped_json: &[u8]) -> Result<String, LpError>;
    /// Downloads a document by key (at most [`MAX_DOWNLOAD`] bytes).
    fn download(&self, code: &str) -> Result<Vec<u8>, LpError>;
}

/// Whether a bytebin key is safe to put in a URL.
pub fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Checks that a base URL (bytebin or editor) is safe to use and to show in a chat link: it
/// must be `https://`, have a host, and consist of URL-safe ASCII only. Credentials (`@`),
/// query strings and fragments (`?`, `#`), quotes, brackets, backslashes, spaces, control
/// characters and non-ASCII text are refused, so the URL can neither leak a password nor break
/// the markup of a clickable chat link.
pub fn check_url(url: &str) -> Result<(), LpError> {
    let refuse = |why: &str| Err(LpError::Http(format!("the URL is not usable: {why}")));
    let Some(rest) = url.strip_prefix("https://") else {
        return refuse("only https:// is allowed");
    };
    if !rest.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':' | b'/' | b'%')
    }) {
        return refuse("it has characters that are not allowed (credentials, query, spaces, ...)");
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || host.starts_with(['.', ':']) {
        return refuse("the host is missing");
    }
    Ok(())
}

/// The key in a `Location` header: the last path segment, whether the server sent a full URL
/// or only the key.
pub fn code_from_location(location: &str) -> Option<String> {
    let code = location.trim().trim_end_matches('/').rsplit('/').next()?;
    valid_code(code).then(|| code.to_owned())
}

/// Adds the missing `/` at the end of a base URL.
pub fn with_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

/// The host part of a URL, for messages. Credentials, the port-less path and any query are
/// never part of the result.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    authority.rsplit('@').next().unwrap_or(authority).to_owned()
}

/// The text for a failed request, with a hint for the status codes a host really answers.
fn describe(error: &ureq::Error) -> LpError {
    let text = match error {
        ureq::Error::StatusCode(code) => match *code {
            404 => "HTTP 404: no such document (wrong or expired code)".to_owned(),
            413 => "HTTP 413: the document is too large for the server".to_owned(),
            429 => "HTTP 429: too many requests, try again later".to_owned(),
            500..=599 => format!("HTTP {code}: the server has a problem, try again later"),
            other => format!("HTTP {other}"),
        },
        ureq::Error::Timeout(_) => "the request timed out".to_owned(),
        other => other.to_string(),
    };
    LpError::Http(text)
}

/// A bytebin server reached with `ureq` over rustls (ring provider, bundled web roots).
pub struct UreqBytebin {
    base: String,
    agent: ureq::Agent,
}

impl UreqBytebin {
    /// A client for a base URL; only `https://` is accepted (see [`check_url`]).
    pub fn new(base: &str) -> Result<Self, LpError> {
        check_url(base)?;
        Ok(Self::build(base, TIMEOUT))
    }

    /// A client for a plain `http://` test server on this machine. Tests only.
    #[cfg(test)]
    pub(super) fn for_tests(base: &str, timeout: Duration) -> Self {
        Self::build(base, timeout)
    }

    fn build(base: &str, timeout: Duration) -> Self {
        // The `ring` provider is used on purpose: `aws-lc` needs cmake and nasm to cross-compile.
        // Its deprecation only concerns post-quantum key exchange, which the hosts do not need.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        // Redirects are never followed: they could lead to another host.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .user_agent(USER_AGENT)
            .tls_config(tls)
            .max_redirects(0)
            .build()
            .into();
        Self {
            base: with_slash(base),
            agent,
        }
    }
}

impl Bytebin for UreqBytebin {
    fn upload(&self, gzipped_json: &[u8]) -> Result<String, LpError> {
        let response = self
            .agent
            .post(format!("{}post", self.base))
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Content-Encoding", "gzip")
            .send(gzipped_json)
            .map_err(|e| describe(&e))?;
        if !response.status().is_success() {
            return Err(LpError::Http(format!(
                "HTTP {}",
                response.status().as_u16()
            )));
        }
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| LpError::Http("the server returned no key".to_owned()))?;
        code_from_location(location)
            .ok_or_else(|| LpError::Http("the server returned an unusable key".to_owned()))
    }

    fn download(&self, code: &str) -> Result<Vec<u8>, LpError> {
        if !valid_code(code) {
            return Err(LpError::BadCode(code.to_owned()));
        }
        let mut response = self
            .agent
            .get(format!("{}{code}", self.base))
            .call()
            .map_err(|e| describe(&e))?;
        if !response.status().is_success() {
            return Err(LpError::Http(format!(
                "HTTP {}",
                response.status().as_u16()
            )));
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_DOWNLOAD as u64)
            .read_to_vec()
            .map_err(|e| describe(&e))?;
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_checked() {
        assert!(valid_code("AbC123_-"));
        for bad in ["", "a/b", "a b", "..", "a?x", &"a".repeat(65)] {
            assert!(!valid_code(bad), "{bad}");
        }
    }

    #[test]
    fn location_headers_become_keys() {
        assert_eq!(code_from_location("abc123").as_deref(), Some("abc123"));
        assert_eq!(
            code_from_location("https://usercontent.luckperms.net/abc123").as_deref(),
            Some("abc123")
        );
        assert_eq!(code_from_location("/x/abc/").as_deref(), Some("abc"));
        assert_eq!(code_from_location("a b"), None);
        assert_eq!(code_from_location(""), None);
    }

    #[test]
    fn urls_are_normalised() {
        assert_eq!(with_slash("https://a.b"), "https://a.b/");
        assert_eq!(with_slash("https://a.b/"), "https://a.b/");
        assert_eq!(
            host_of("https://usercontent.luckperms.net/"),
            "usercontent.luckperms.net"
        );
    }

    #[test]
    fn plain_http_is_refused() {
        assert!(UreqBytebin::new("http://example.com/").is_err());
    }
}
