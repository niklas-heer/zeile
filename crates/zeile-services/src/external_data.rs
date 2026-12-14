//! Bounded external data I/O for plugins: one workspace text file, or one HTTPS GET.
//!
//! Callers check the plugin's grant first; these functions only enforce what must hold
//! for every request. A file must resolve, without following symlinks, to a regular file
//! inside the workspace. A fetch runs `curl` without the user's `.curlrc`, environment,
//! cookies, or netrc, allows only `https`, follows no redirects, and stops at a time and
//! size limit. Both refuse bodies that are not UTF-8 text.

use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Longest a fetch may take, including the connection.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT_SECS: &str = "5";
/// Separates the response metadata `curl` writes to stderr from its error text.
const META_MARK: &str = "\nzeile-data-meta ";

/// A finished HTTPS GET.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsResponse {
    pub status: i64,
    pub content_type: String,
    pub body: String,
}

/// Reads workspace-relative `rel` under `root` as UTF-8 text of at most `max_bytes`.
pub fn read_workspace_text(root: &Path, rel: &str, max_bytes: usize) -> Result<String, String> {
    let rel_path = Path::new(rel);
    if rel.is_empty()
        || rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("not a plain workspace-relative path".into());
    }
    // Resolve each segment against a pinned parent. An allowed directory
    // must not grant access through links, even to another workspace file.
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, openat};
        let mut parent = std::fs::File::open(root).map_err(|e| e.to_string())?;
        let mut parts = rel_path.components().peekable();
        while let Some(part) = parts.next() {
            let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            if parts.peek().is_some() {
                flags |= OFlags::DIRECTORY;
            }
            parent = openat(&parent, part.as_os_str(), flags, Mode::empty())
                .map(std::fs::File::from)
                .map_err(|e| e.to_string())?;
        }
        parent
    };
    #[cfg(not(unix))]
    let file = {
        let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        let path = root.join(rel_path);
        if path != std::fs::canonicalize(&path).map_err(|e| e.to_string())? {
            return Err("File links are not allowed".into());
        }
        std::fs::File::open(path).map_err(|e| e.to_string())?
    };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!("larger than {} KiB", max_bytes / 1024));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > max_bytes {
        return Err(format!("larger than {} KiB", max_bytes / 1024));
    }
    String::from_utf8(bytes).map_err(|_| "not UTF-8 text".into())
}

/// HTTPS GET of `url`, which the caller has already parsed and checked. A redirect comes
/// back as its 3xx status with an empty body; it is never followed.
pub fn https_get(url: &str, max_bytes: usize) -> Result<HttpsResponse, String> {
    https_get_with(Command::new("/usr/bin/curl"), url, max_bytes, FETCH_TIMEOUT)
}

fn https_get_with(
    mut cmd: Command,
    url: &str,
    max_bytes: usize,
    timeout: Duration,
) -> Result<HttpsResponse, String> {
    if !url.starts_with("https://") {
        return Err("only https:// URLs are allowed".into());
    }
    // No ambient configuration or credentials: no `.curlrc` (`-q`, which must come
    // first), no inherited environment (proxies, `CURL_HOME`, `SSLKEYLOGFILE`), and no
    // netrc or cookies, which `curl` only uses when asked to.
    cmd.env_clear();
    for key in ["PATH", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let max_time = timeout.as_secs().max(1).to_string();
    let write_out = format!("%{{stderr}}{META_MARK}%{{http_code}} %{{content_type}}\n");
    cmd.args(["-q", "--silent", "--show-error", "--globoff"])
        .args([
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-redirs",
            "0",
        ])
        .args([
            "--connect-timeout",
            CONNECT_TIMEOUT_SECS,
            "--max-time",
            &max_time,
        ])
        .args(["--max-filesize", &max_bytes.to_string()])
        .args(["--user-agent", "Zeile", "--header", "Accept: */*"])
        .args(["--write-out", &write_out, "--output", "-", "--"])
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "curl is not installed".to_owned(),
        _ => format!("curl: {e}"),
    })?;
    let limit = max_bytes as u64 + 1;
    let over = Arc::new(AtomicBool::new(false));
    let stdout = child.stdout.take().map(|p| {
        let over = over.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.take(limit).read_to_end(&mut buf);
            if buf.len() as u64 >= limit {
                over.store(true, Ordering::Relaxed);
            }
            buf
        })
    });
    let stderr = child.stderr.take().map(|p| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.take(16 * 1024).read_to_end(&mut buf);
            buf
        })
    });
    // `curl` enforces `--max-time`; this guards against a stuck child.
    let deadline = Instant::now() + timeout + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if over.load(Ordering::Relaxed) || Instant::now() >= deadline => {
                // A body past the limit, or a stuck transfer: stop it.
                let _ = child.kill();
                let _ = child.wait();
                if over.load(Ordering::Relaxed) {
                    return Err(format!("response is larger than {} KiB", max_bytes / 1024));
                }
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(format!("curl: {e}")),
        }
    }
    let body = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = String::from_utf8_lossy(&err);
    let (message, meta) = match err.rfind(META_MARK) {
        Some(at) => (&err[..at], err[at + META_MARK.len()..].trim()),
        None => (err.as_ref(), ""),
    };
    if body.len() > max_bytes {
        return Err(format!("response is larger than {} KiB", max_bytes / 1024));
    }
    let (code, content_type) = meta.split_once(' ').unwrap_or((meta, ""));
    let status: i64 = code.parse().unwrap_or(0);
    if status == 0 {
        let message = message.trim();
        let message = message.strip_prefix("curl: ").unwrap_or(message);
        return Err(if message.is_empty() {
            "request failed".into()
        } else {
            message
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect()
        });
    }
    let body = String::from_utf8(body).map_err(|_| "response is not UTF-8 text".to_owned())?;
    Ok(HttpsResponse {
        status,
        content_type: content_type.trim().chars().take(200).collect(),
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("zeile-data-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn workspace_reads_are_bounded_text_inside_the_root() {
        let root = dir("read");
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data/a.txt"), "hello").unwrap();
        std::fs::write(root.join("big.txt"), "x".repeat(32)).unwrap();
        std::fs::write(root.join("bin"), [0xff, 0xfe]).unwrap();
        assert_eq!(
            read_workspace_text(&root, "data/a.txt", 16).unwrap(),
            "hello"
        );
        assert!(read_workspace_text(&root, "big.txt", 16).is_err());
        assert!(read_workspace_text(&root, "bin", 16).is_err());
        assert!(read_workspace_text(&root, "data", 16).is_err());
        assert!(read_workspace_text(&root, "../x", 16).is_err());
        assert!(read_workspace_text(&root, "/etc/passwd", 16).is_err());
        assert!(read_workspace_text(&root, "missing", 16).is_err());
        #[cfg(unix)]
        {
            let outside = dir("read-outside");
            std::fs::write(outside.join("secret"), "s").unwrap();
            std::os::unix::fs::symlink(outside.join("secret"), root.join("link")).unwrap();
            assert!(read_workspace_text(&root, "link", 16).is_err());
            std::os::unix::fs::symlink(root.join("big.txt"), root.join("data/redirect")).unwrap();
            std::os::unix::fs::symlink(root.join("data"), root.join("redirect")).unwrap();
            assert!(read_workspace_text(&root, "data/redirect", 64).is_err());
            assert!(read_workspace_text(&root, "redirect/a.txt", 64).is_err());
            let _ = std::fs::remove_dir_all(&outside);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fetch_refuses_other_schemes_before_spawning() {
        let cmd = Command::new("/nonexistent/curl");
        assert!(https_get_with(cmd, "http://example.com/", 16, FETCH_TIMEOUT).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn fetch_passes_strict_flags_and_parses_metadata() {
        // A stand-in `curl` that echoes its arguments as the body and reports metadata.
        let d = dir("fetch");
        let fake = d.join("curl");
        std::fs::write(
            &fake,
            "#!/bin/sh\nprintf '%s ' \"$@\"\nprintf 'HOME=%s' \"$HOME\"\nprintf '\\nzeile-data-meta 200 text/plain\\n' >&2\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let r = https_get_with(
            Command::new(&fake),
            "https://example.com/x",
            4096,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.content_type, "text/plain");
        assert!(r.body.starts_with("-q "), "{}", r.body);
        for flag in [
            "--proto =https",
            "--max-redirs 0",
            "-- https://example.com/x",
        ] {
            assert!(r.body.contains(flag), "{flag}: {}", r.body);
        }
        assert!(!r.body.contains("-L ") && !r.body.contains("--netrc"));
        assert!(
            r.body.ends_with("HOME="),
            "environment is cleared: {}",
            r.body
        );
        let small = https_get_with(
            Command::new(&fake),
            "https://example.com/x",
            8,
            Duration::from_secs(5),
        );
        assert!(small.unwrap_err().contains("larger"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
