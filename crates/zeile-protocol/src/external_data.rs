//! Shapes and limits shared by the external data externs (`editor.read_workspace_file`,
//! `editor.fetch_https`).
//!
//! The broker checks the syntax of a request with [`check_request_id`] and
//! [`HttpsUrl::parse`]; the app then checks it against the user's allowlist and performs
//! the I/O off the input thread. Every answer reaches the plugin as
//! `Event::WorkDone(id, payload_json)` where the payload is a [`DataReply`].

use serde::{Deserialize, Serialize};

/// Longest request id, in bytes.
pub const MAX_DATA_ID_BYTES: usize = 128;
/// Longest URL a plugin may ask for, in bytes.
pub const MAX_DATA_URL_BYTES: usize = 2048;
/// Largest file or response body delivered to a plugin, in bytes.
pub const MAX_DATA_BODY_BYTES: usize = 128 * 1024;
/// Data requests one plugin run may queue.
pub const MAX_DATA_REQUESTS_PER_RUN: usize = 4;
/// `DataReply.kind` of a workspace file read.
pub const DATA_KIND_FILE: &str = "file";
/// `DataReply.kind` of an HTTPS GET.
pub const DATA_KIND_HTTPS: &str = "https";

/// The answer to one data request (`editor.DataReply`), delivered as JSON in
/// `Event::WorkDone(id, payload_json)`. `target` repeats the normalized path or URL the
/// host acted on, so a plugin can match the answer to its request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataReply {
    pub id: String,
    pub ok: bool,
    /// [`DATA_KIND_FILE`] or [`DATA_KIND_HTTPS`].
    pub kind: String,
    pub target: String,
    /// HTTP status code, or `0` for a file or a request that never reached the server.
    pub status: i64,
    pub content_type: String,
    /// UTF-8 text, at most [`MAX_DATA_BODY_BYTES`].
    pub body: String,
    /// Why `ok` is false; empty otherwise.
    pub error: String,
}

impl DataReply {
    /// A refused or failed request without a body.
    pub fn failed(id: &str, kind: &str, target: &str, error: impl Into<String>) -> Self {
        Self {
            id: id.to_owned(),
            ok: false,
            kind: kind.to_owned(),
            target: target.to_owned(),
            status: 0,
            content_type: String::new(),
            body: String::new(),
            error: error.into(),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// A request id is 1 to [`MAX_DATA_ID_BYTES`] bytes without control characters.
pub fn check_request_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("empty request id".into());
    }
    if id.len() > MAX_DATA_ID_BYTES {
        return Err(format!(
            "request id is longer than {MAX_DATA_ID_BYTES} bytes"
        ));
    }
    if id.chars().any(char::is_control) {
        return Err("request id contains control characters".into());
    }
    Ok(())
}

/// A strictly parsed `https://` URL: lowercase host name, optional port, a path without
/// dot segments or encoded separators, an optional query, and no user info or fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsUrl {
    pub host: String,
    /// `None` for the default port 443.
    pub port: Option<u16>,
    /// Starts with `/`.
    pub path: String,
    /// Without the leading `?`; empty when absent.
    pub query: String,
}

impl HttpsUrl {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.len() > MAX_DATA_URL_BYTES {
            return Err(format!("URL is longer than {MAX_DATA_URL_BYTES} bytes"));
        }
        if !raw.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("URL must be printable ASCII without spaces".into());
        }
        let rest = raw
            .strip_prefix("https://")
            .ok_or("only https:// URLs are allowed")?;
        if rest.contains('#') {
            return Err("URL fragments are not allowed".into());
        }
        if rest.contains('\\') {
            return Err("URL contains a backslash".into());
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if authority.contains('@') {
            return Err("URLs with user names or passwords are not allowed".into());
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => {
                let port: u16 = port
                    .parse()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or("invalid port")?;
                (host, (port != 443).then_some(port))
            }
            None => (authority, None),
        };
        let host = host.to_ascii_lowercase();
        let host_ok = !host.is_empty()
            && host.len() <= 253
            && host
                .split('.')
                .all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
        if !host_ok {
            return Err("invalid host name".into());
        }
        let (path, query) = match tail.split_once('?') {
            Some((path, query)) => (path, query),
            None => (tail, ""),
        };
        let path = if path.is_empty() { "/" } else { path };
        let lower = path.to_ascii_lowercase();
        if ["%2e", "%2f", "%5c", "%00"]
            .iter()
            .any(|e| lower.contains(e))
        {
            return Err("URL path contains encoded dots or separators".into());
        }
        if path.split('/').any(|s| s == "." || s == "..") {
            return Err("URL path contains `.` or `..` segments".into());
        }
        Ok(Self {
            host,
            port,
            path: path.to_owned(),
            query: query.to_owned(),
        })
    }

    /// Whether this URL falls under the allowlist `prefix`: same host and port, and the
    /// same path, or a path below it when `prefix` ends with `/`. A prefix never matches
    /// on its query.
    pub fn is_under(&self, prefix: &HttpsUrl) -> bool {
        if self.host != prefix.host || self.port != prefix.port || !prefix.query.is_empty() {
            return false;
        }
        if prefix.path.ends_with('/') {
            self.path.starts_with(&prefix.path)
        } else {
            self.path == prefix.path
        }
    }

    /// The canonical form the host fetches.
    pub fn to_url(&self) -> String {
        let mut out = format!("https://{}", self.host);
        if let Some(port) = self.port {
            out.push_str(&format!(":{port}"));
        }
        out.push_str(&self.path);
        if !self.query.is_empty() {
            out.push('?');
            out.push_str(&self.query);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_parse_strictly() {
        let u = HttpsUrl::parse("https://API.example.com/v1/x?q=1").unwrap();
        assert_eq!(u.host, "api.example.com");
        assert_eq!(u.port, None);
        assert_eq!(u.to_url(), "https://api.example.com/v1/x?q=1");
        assert_eq!(
            HttpsUrl::parse("https://h.io:8443").unwrap().to_url(),
            "https://h.io:8443/"
        );
        assert_eq!(HttpsUrl::parse("https://h.io:443/").unwrap().port, None);
        for bad in [
            "http://example.com/",
            "file:///etc/passwd",
            "https://user:pw@example.com/",
            "https://example.com/a#frag",
            "https://example.com/a/../b",
            "https://example.com/a/%2e%2e/b",
            "https://example.com/a%2Fb",
            "https://exa mple.com/",
            "https://[::1]/",
            "https://example.com:0/",
            "https://example.com:99999/",
            "https:///path",
            "https://-bad.com/",
            "https://example.com\\@evil.com/",
            "HTTPS://example.com/",
        ] {
            assert!(HttpsUrl::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn prefixes_match_host_port_and_path() {
        let p = |s| HttpsUrl::parse(s).unwrap();
        let dir = p("https://api.example.com/v1/");
        assert!(p("https://api.example.com/v1/weather?x=1").is_under(&dir));
        assert!(!p("https://api.example.com/v2/weather").is_under(&dir));
        assert!(!p("https://api.example.com/v1").is_under(&dir));
        assert!(!p("https://evil.example.com/v1/x").is_under(&dir));
        assert!(!p("https://api.example.com:8443/v1/x").is_under(&dir));
        let exact = p("https://api.example.com/status");
        assert!(p("https://api.example.com/status?verbose=1").is_under(&exact));
        assert!(!p("https://api.example.com/status/more").is_under(&exact));
        assert!(!p("https://api.example.com/x").is_under(&p("https://api.example.com/x?y=1")));
    }

    #[test]
    fn ids_are_bounded() {
        assert!(check_request_id("weather").is_ok());
        assert!(check_request_id("").is_err());
        assert!(check_request_id("a\nb").is_err());
        assert!(check_request_id(&"x".repeat(MAX_DATA_ID_BYTES + 1)).is_err());
    }
}
