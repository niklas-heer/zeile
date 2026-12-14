//! A single reviewed feed. Network input never supplies paths or additional URLs.
//! Keep the exact inspected bundle until the user asks to install it.
use crate::environments::{ChooserTarget, EnvironmentBundle, preview_bundle};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use zeile_ui_rune::{EnvironmentRow, UiWaker};

const URL: &str = "https://raw.githubusercontent.com/niklas-heer/zeile/main/presets/gallery.json";
const LOCAL: &str = include_str!("../../../presets/gallery.json");
const LIMIT: usize = 2 * 1024 * 1024;
type Entries = Vec<(EnvironmentRow, ChooserTarget)>;
type Reply = Result<(Entries, &'static str), String>;

pub(crate) struct GalleryJob(mpsc::Receiver<Reply>);

fn download() -> Result<String, String> {
    let mut child = Command::new("/usr/bin/curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--proto",
            "=https",
            "--max-time",
            "10",
            "--connect-timeout",
            "4",
            URL,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut data = String::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(LIMIT as u64 + 1)
        .read_to_string(&mut data);
    if result.is_err() || data.len() > LIMIT {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if result.is_err() || data.len() > LIMIT || !status.success() {
        return Err("Could not read gallery".into());
    }
    Ok(data)
}

fn parse(data: &str) -> Result<Entries, String> {
    if data.len() > LIMIT {
        return Err("Gallery too large".into());
    }
    let bundles: Vec<EnvironmentBundle> = serde_json::from_str(data).map_err(|e| e.to_string())?;
    if !(1..=16).contains(&bundles.len()) {
        return Err("Expected 1 to 16 profiles".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    bundles
        .into_iter()
        .map(|b| {
            if !seen.insert(b.name.clone()) || crate::environments::example(&b.name).is_some() {
                return Err("Duplicate gallery profile".into());
            }
            let preview = preview_bundle(&b, "gallery", None)?;
            let row = EnvironmentRow {
                name: b.name.clone(),
                title: b.title.clone(),
                description: b.description.clone(),
                badge: "Gallery".into(),
                preview,
                ..Default::default()
            };
            Ok((row, ChooserTarget::Gallery(Box::new(b))))
        })
        .collect()
}

fn load(online: bool) -> Reply {
    if online && let Ok(entries) = download().and_then(|data| parse(&data)) {
        return Ok((entries, "GitHub · main"));
    }
    parse(LOCAL).map(|entries| (entries, "Bundled copy"))
}

impl GalleryJob {
    pub(crate) fn start(online: bool, waker: Arc<Mutex<Option<UiWaker>>>) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        if !online {
            let _ = tx.send(load(false));
        } else {
            std::thread::Builder::new()
                .name("zeile-gallery".into())
                .stack_size(8 * 1024 * 1024)
                .spawn(move || {
                    let result = std::panic::catch_unwind(|| load(true))
                        .unwrap_or_else(|_| Err("Gallery check failed".into()));
                    if tx.send(result).is_ok()
                        && let Some(wake) = waker.lock().ok().and_then(|guard| guard.clone())
                    {
                        wake();
                    }
                })
                .map_err(|e| e.to_string())?;
        }
        Ok(Self(rx))
    }
    pub(crate) fn poll(&self) -> Option<Reply> {
        match self.0.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("Gallery worker stopped".into())),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}
#[test]
fn gallery_checks_sources_and_rejects_embedded_authority() {
    let entries = parse(LOCAL).unwrap();
    assert!(entries.iter().any(|(row, _)| {
        row.preview
            .plugins
            .iter()
            .any(|p| !p.capabilities.is_empty())
    }));
    for forbidden in ["../bad.mr", "capabilities.json", "languages.toml"] {
        assert!(parse(&LOCAL.replace("plugins/line_count.mr", forbidden)).is_err());
    }
    assert!(parse(&LOCAL.replace("review-desk", "field-notes")).is_err());
    assert!(parse(&LOCAL.replace("pub pure fn config", "invalid")).is_err());
}
