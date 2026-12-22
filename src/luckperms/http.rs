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

/// The host part of a URL, for messages.
pub fn host_of(url: &str) -> String {
    url.split("://")
        .last()
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_owned()
}

/// A bytebin server reached with `ureq` over rustls (ring provider, bundled web roots).
pub struct UreqBytebin {
    base: String,
    agent: ureq::Agent,
}

impl UreqBytebin {
    /// A client for a base URL; only `https://` is accepted.
    pub fn new(base: &str) -> Result<Self, LpError> {
        if !base.starts_with("https://") {
            return Err(LpError::Http(format!("{base} is not an https:// URL")));
        }
        // The `ring` provider is used on purpose: `aws-lc` needs cmake and nasm to cross-compile.
        // Its deprecation only concerns post-quantum key exchange, which the hosts do not need.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .user_agent(USER_AGENT)
            .tls_config(tls)
            .max_redirects(0)
            .build()
            .into();
        Ok(Self {
            base: with_slash(base),
            agent,
        })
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
            .map_err(|e| LpError::Http(e.to_string()))?;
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
            .map_err(|e| LpError::Http(e.to_string()))?;
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_DOWNLOAD as u64)
            .read_to_vec()
            .map_err(|e| LpError::Http(e.to_string()))?;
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
