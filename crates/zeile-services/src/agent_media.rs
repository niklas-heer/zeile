//! Attachments are immutable snapshots. Only the display name goes into history.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
const BYTES: usize = 6 * 1024 * 1024;
#[derive(Clone, PartialEq, Eq)]
pub struct AgentAttachment {
    pub name: String,
    mime: &'static str,
    data: Arc<[u8]>,
}

impl AgentAttachment {
    pub fn file(path: &Path) -> Result<Self, String> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("Choose a file")?;
        if !path.is_file() {
            return Err("Choose a regular file".into());
        }
        let mut data = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(BYTES as u64 + 1).read_to_end(&mut data))
            .map_err(|e| e.to_string())?;
        Self::new(name, data.into())
    }
    pub fn new(name: &str, data: Arc<[u8]>) -> Result<Self, String> {
        if data.is_empty() || data.len() > BYTES {
            return Err("Choose a nonempty file up to 6 MiB".into());
        }
        let mime = if data.starts_with(b"\x89PNG\r\n\x1a\n") {
            "image/png"
        } else if data.starts_with(&[255, 216, 255]) {
            "image/jpeg"
        } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
            "image/webp"
        } else if data.starts_with(b"%PDF-") {
            "application/pdf"
        } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE") {
            "audio/wav"
        } else if data.starts_with(b"ID3") {
            "audio/mpeg"
        } else if data.get(4..8) == Some(b"ftyp") && name.to_ascii_lowercase().ends_with(".mp4") {
            "video/mp4"
        } else if data.len() <= 32768 && !data.contains(&0) && std::str::from_utf8(&data).is_ok() {
            "text/plain"
        } else {
            return Err(
                "Use PNG, JPEG, WebP, PDF, WAV, MP3, MP4 or UTF-8 text up to 32 KiB".into(),
            );
        };
        Ok(Self {
            name: name.chars().filter(|c| !c.is_control()).take(120).collect(),
            mime,
            data,
        })
    }
    pub fn check(files: &[Self], provider: &str) -> Result<(), String> {
        if files.len() > 4 || files.iter().map(|f| f.data.len()).sum::<usize>() > BYTES {
            return Err("Attach up to four files, 6 MiB total".into());
        }
        for f in files {
            let ok = match f.mime {
                "text/plain" => true,
                "application/pdf" => matches!(provider, "claude" | "anthropic-api" | "gemini-api"),
                m if m.starts_with("image/") => provider != "gemini",
                _ => provider == "gemini-api",
            };
            if !ok {
                return Err(format!(
                    "{} cannot send {} here. Choose a compatible provider or remove the file.",
                    provider, f.mime
                ));
            }
        }
        Ok(())
    }
    pub fn prepare(files: &[Self], prompt: &mut String) -> Vec<Self> {
        for f in files.iter().filter(|f| f.mime == "text/plain") {
            prompt.push_str(&format!(
                "\n\nAttached text ({})\n{}",
                f.name,
                String::from_utf8_lossy(&f.data)
            ));
        }
        files
            .iter()
            .filter(|f| f.mime != "text/plain")
            .cloned()
            .collect()
    }
}

pub(crate) fn content(id: &str, prompt: &str, files: &[AgentAttachment]) -> Value {
    let mut parts = Vec::new();
    for file in files {
        let data = STANDARD.encode(&file.data);
        let mime = file.mime;
        parts.push(match id{
            "claude"|"anthropic-api"=>json!({"type":if mime=="application/pdf"{"document"}else{"image"},"source":{"type":"base64","media_type":mime,"data":data}}),
            "openai-api"=>json!({"type":"input_image","image_url":format!("data:{mime};base64,{data}")}),
            "openrouter"=>json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{data}")}}),
            "ollama"=>json!(data),
            "gemini-api"=>json!({"inlineData":{"mimeType":mime,"data":data}}),
            _=>json!({"type":"image","mimeType":mime,"data":data}),
        });
    }
    match id {
        "ollama" => {}
        "gemini-api" => parts.push(json!({"text":prompt})),
        "openai-api" => parts.push(json!({"type":"input_text","text":prompt})),
        _ => parts.push(json!({"type":"text","text":prompt})),
    }
    Value::Array(parts)
}

pub(crate) struct Staged(PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Staged {
    pub(crate) fn private_directory() -> Result<Self, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        Self::create(std::env::temp_dir().join(format!(
            "zeile-agent-{}-{now}-{}",
            std::process::id(),
            Self::next()
        )))
        .map_err(|e| e.to_string())
    }

    /// [`Self::private_directory`] for a socket. On macOS it is next to the sockets of the
    /// editors, with a short name: a socket's path has at most 104 bytes there, and `TMPDIR`
    /// alone may be longer.
    pub(crate) fn socket_directory() -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            let base = crate::live::live_runtime_dir().map_err(|e| e.to_string())?;
            loop {
                let name = format!("agent-{}-{}", std::process::id(), Self::next());
                match Self::create(base.join(name)) {
                    // Left behind by a crashed editor that had the same process id.
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    created => return created.map_err(|e| e.to_string()),
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        Self::private_directory()
    }

    fn next() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    /// Creates `dir` so that only this user can enter it.
    fn create(dir: PathBuf) -> std::io::Result<Self> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(Self(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn stage(
        files: &[AgentAttachment],
        provider: &str,
        args: &mut Vec<String>,
    ) -> Result<Self, String> {
        let temp = Self::private_directory()?;

        let mut flags = Vec::new();
        for (i, f) in files.iter().enumerate() {
            let path = temp
                .0
                .join(format!("{i}.{}", f.mime.trim_start_matches("image/")));
            std::fs::write(&path, &f.data).map_err(|e| e.to_string())?;
            let path = path.to_str().ok_or("Temporary path is not UTF-8")?;
            if provider == "pi" {
                flags.push(format!("@{path}"));
            } else {
                flags.extend(["--image".into(), path.into()]);
            }
        }
        let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.splice(at..at, flags);
        Ok(temp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attachments_use_native_blocks_and_private_transient_files() {
        let image = AgentAttachment::new("x.png", b"\x89PNG\r\n\x1a\n".as_slice().into()).unwrap();
        let files = [image];
        let parts = content("claude", "hi", &files);
        assert_eq!(parts[0]["source"]["media_type"], "image/png");
        assert_eq!(parts[1]["text"], "hi");
        assert_eq!(
            content("openai-api", "hi", &files)[0]["type"],
            "input_image"
        );
        assert_eq!(
            content("gemini-api", "hi", &files)[0]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(content("acp", "hi", &files)[0]["type"], "image");
        assert!(AgentAttachment::check(&files, "gemini").is_err());
        let mut args = vec!["exec".into(), "--".into(), "prompt".into()];
        let temp = Staged::stage(&files, "codex", &mut args).unwrap();
        assert_eq!(args[1], "--image");
        assert_eq!(std::fs::read(&args[2]).unwrap(), files[0].data.as_ref());
        drop(temp);
        assert!(!Path::new(&args[2]).exists());
        assert!(AgentAttachment::new("huge", vec![1; BYTES + 1].into()).is_err());
    }
}
