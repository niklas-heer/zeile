use super::*;
use std::sync::mpsc::{self, Receiver};

type Reply = Result<zeile_services::AgentCatalog, String>;
#[derive(Default)]
pub(super) struct Catalog {
    pub(super) picks: Vec<String>,
    details: BTreeMap<String, BTreeMap<String, zeile_services::ModelInfo>>,
    pending: BTreeMap<String, Receiver<Reply>>,
    status: BTreeMap<String, String>,
    models: BTreeMap<String, Vec<String>>,
    pub(super) query: String,
    pub(super) index: usize,
    scan: Option<Scan>,
}

/// A search for installed agents, with the paths it looks at.
struct Scan {
    paths: BTreeMap<String, PathBuf>,
    found: Receiver<Vec<ProviderStatus>>,
}

impl AgentStudio {
    pub(super) fn catalog_view(&self) -> zeile_ui_rune::ModelPicker {
        zeile_ui_rune::ModelPicker {
            query: self.catalog.query.clone(),
            index: self.catalog.index,
            status: self.catalog.status.clone(),
            defaults: self.prefs.models.clone(),
            focus_only: self.prefs.focus_only,
            picks: self.catalog.picks.clone(),
            effort: self.effort(&self.composer.provider_id, &self.composer.model),
            ..Default::default()
        }
    }
}

impl Controller {
    /// Looks for an agent that can change the window once more after there was none, on a
    /// thread of its own.
    pub(crate) fn find_agents(&mut self) {
        let real = self.agents_live();
        let a = &mut self.agents;
        let mut ready = a.providers.iter().filter(|p| p.available);
        if !real
            || a.catalog.scan.is_some()
            || ready.any(|p| zeile_services::live_agent_support(&p.id).is_ok())
        {
            return;
        }
        let paths = a.prefs.paths.clone();
        let (tx, rx) = mpsc::channel();
        a.catalog.scan = Some(Scan {
            paths: paths.clone(),
            found: rx,
        });
        let waker = self.waker.clone();
        let _ = std::thread::Builder::new()
            .name("zeile-agents".into())
            .spawn(move || {
                let found = zeile_services::discover_with_paths(&paths);
                if tx.send(found).is_ok()
                    && let Some(wake) = waker.lock().ok().and_then(|w| w.clone())
                {
                    wake();
                }
            });
    }

    fn poll_agent_scan(&mut self) {
        let a = &mut self.agents;
        let Some(scan) = &a.catalog.scan else {
            return;
        };
        let found = match scan.found.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            // Paths set meanwhile were looked at when they were set.
            found => found.ok().filter(|_| scan.paths == a.prefs.paths),
        };
        a.catalog.scan = None;
        if let Some(found) = found {
            self.replace_discovery(found);
            self.agents_changed();
        }
    }

    pub(super) fn scan_models(&mut self, all: bool, force: bool) {
        if !self.agents_live() {
            return;
        }
        let a = &mut self.agents;
        for provider in &a.providers {
            let id = provider.id.clone();
            if !provider.available
                || (!all && id != a.composer.provider_id)
                || a.catalog.pending.contains_key(&id)
                || (!force && a.catalog.status.contains_key(&id))
            {
                continue;
            }
            // Adapters can create a session. Only start these on an explicit refresh.
            if !force && (id.starts_with("acp") || id == "gemini") {
                continue;
            }
            let path = a.prefs.paths.get(&id).cloned();
            let (tx, rx) = mpsc::channel();
            let waker = self.waker.clone();
            a.catalog.pending.insert(id.clone(), rx);
            a.catalog
                .status
                .insert(id.clone(), "Checking models…".into());
            let _ = std::thread::Builder::new()
                .name("zeile-models".into())
                .spawn(move || {
                    let result = zeile_services::discover_agent_catalog(&id, path.as_deref());
                    if tx.send(result).is_ok()
                        && let Some(wake) = waker.lock().ok().and_then(|w| w.clone())
                    {
                        wake()
                    }
                });
        }
    }

    pub(crate) fn poll_agent_models(&mut self) {
        self.poll_agent_scan();
        let a = &mut self.agents;
        if a.catalog.pending.is_empty() {
            return;
        }
        let mut ready = Vec::new();
        a.catalog.pending.retain(|id, rx| {
            let result = match rx.try_recv() {
                Ok(v) => v,
                Err(mpsc::TryRecvError::Disconnected) => Err("Cannot start model discovery".into()),
                Err(mpsc::TryRecvError::Empty) => return true,
            };
            ready.push((id.clone(), result));
            false
        });
        if ready.is_empty() {
            return;
        }
        for (id, result) in ready {
            if let Some(provider) = a.providers.iter_mut().find(|p| p.id == id) {
                let status = match result {
                    Ok(reply) => {
                        let models = reply.models;
                        a.catalog.details.insert(id.clone(), reply.details);
                        let count = models.len();
                        provider.models.clone_from(&models);
                        a.catalog.models.insert(id.clone(), models);
                        format!("{count} discovered")
                    }
                    Err(e) => {
                        if a.catalog.models.contains_key(&id) {
                            "Refresh failed · showing last list".into()
                        } else {
                            e
                        }
                    }
                };
                a.catalog.status.insert(id, status);
            }
        }
        self.agents_changed();
    }

    pub(super) fn update_model_default(&mut self, model: Option<String>) {
        let id = self.agents.composer.provider_id.clone();
        let mut prefs = self.agents.prefs.clone();
        if let Some(m) = model {
            if !zeile_services::valid_model_id(&m) {
                self.agents.notice = "Invalid model ID".into();
                return;
            }
            prefs.models.insert(id.clone(), m);
        } else {
            prefs.models.remove(&id);
        }
        prefs.preferred_provider = id.clone();
        if let Err(e) = self.save_agent_preferences(prefs) {
            self.agents.notice = e;
            return;
        }
        self.agents.ask_next(&id);
        if self.agents.active.is_empty()
            && let Some(p) = self.agents.provider(&id)
        {
            self.agents.composer.model = self.agents.preferred_model(p)
        }
        self.agents.notice = "Saved for new threads".into();
    }

    pub(super) fn replace_discovery(&mut self, mut providers: Vec<ProviderStatus>) {
        let a = &mut self.agents;
        let known = |id: &String| providers.iter().any(|p| p.id == *id);
        a.catalog.pending.retain(|id, _| known(id));
        a.catalog.status.retain(|id, _| known(id));
        a.catalog.models.retain(|id, _| known(id));
        for p in &mut providers {
            if a.provider(&p.id)
                .is_some_and(|old| old.detail == p.detail && old.available == p.available)
            {
                if let Some(m) = a.catalog.models.get(&p.id) {
                    p.models.clone_from(m)
                }
            } else {
                a.catalog.status.remove(&p.id);
                a.catalog.pending.remove(&p.id);
                a.catalog.models.remove(&p.id);
                a.catalog.details.remove(&p.id);
            }
        }
        a.set_providers(providers);
    }
}

impl AgentStudio {
    fn info(&self, p: &str, m: &str) -> Option<&zeile_services::ModelInfo> {
        self.catalog.details.get(p)?.get(m)
    }
    fn levels(&self, p: &str, m: &str) -> Vec<String> {
        self.info(p, m)
            .and_then(|i| i.levels.clone())
            .unwrap_or_else(|| {
                zeile_services::reasoning_levels(p)
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            })
    }
    pub(super) fn effort(&self, p: &str, m: &str) -> String {
        self.prefs
            .efforts
            .get(&format!("{p}/{m}"))
            .filter(|e| self.levels(p, m).contains(e))
            .cloned()
            .unwrap_or_default()
    }
    fn rates(&self, p: &str, m: &str) -> Option<(f64, f64)> {
        if let Some((a, b)) = self.prefs.rates.get(&format!("{p}/{m}")) {
            return Some((rate(a)?, rate(b)?));
        }
        self.info(p, m)?.rates
    }
    pub(super) fn estimate(&self, p: &str, t: &AgentTurn) -> Option<f64> {
        let (a, b) = self.rates(p, &t.model)?;
        Some((a * t.usage.input? as f64 + b * t.usage.output? as f64) / 1e6)
    }
    pub(super) fn describe_model(&self, v: &mut AgentStudioView) {
        let p = &v.composer.provider_id;
        v.catalog.can_adjust = !self.levels(p, &v.composer.model).is_empty();
        if !v.model_menu {
            return;
        }
        let choices = v.model_choices();
        let Some(m) = choices.get(v.catalog.index.min(choices.len().saturating_sub(1))) else {
            return;
        };
        let name = m.rsplit('/').next().unwrap_or(m).to_ascii_lowercase();
        let any = |names: &[&str]| names.iter().any(|k| name.contains(k));
        let fit = if any(&["mini", "flash", "haiku", "nano", "lite", "fast"]) {
            "Quick edits and summaries"
        } else if any(&["codex", "coder", "code-"]) {
            "Code changes and review"
        } else if any(&["opus", "reason", "thinking", "o3", "o1", "deep"])
            || name
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|part| part == "pro")
        {
            "Planning and complex reasoning"
        } else if any(&["embed"]) {
            "Embeddings"
        } else {
            "General assistance"
        };
        let mut detail = format!("Suggested use · {fit}");
        if let Some(n) = self.info(p, m).and_then(|i| i.window) {
            detail += &format!("   ·   {n} token window");
        }
        v.catalog.detail = detail;
        let levels = self.levels(p, m);
        if !levels.is_empty() {
            v.catalog.highlighted_effort = effort_label(&self.effort(p, m)).into();
        }
        let mut metrics = Vec::new();
        let mut time = 0.;
        let mut tokens = 0.;
        let mut runs = 0;
        for t in self
            .threads
            .iter()
            .filter(|t| t.provider_id == *p)
            .flat_map(|t| &t.turns)
            .filter(|t| {
                t.model == *m && t.role == "assistant" && t.error.is_none() && t.duration_ms > 0
            })
        {
            if let Some(n) = t.usage.output {
                time += t.duration_ms as f64;
                tokens += n as f64;
                runs += 1;
            }
        }
        metrics.push(if runs == 0 {
            "No local timing yet".into()
        } else {
            format!("{:.1} tok/s · {runs} runs", 1000. * tokens / time)
        });
        metrics.push(self.rates(p, m).map_or_else(
            || "Price unknown · set with /rate".into(),
            |(a, b)| format!("${a} in  /  ${b} out per 1M tokens"),
        ));
        v.catalog.performance = metrics.join("    ·    ");
    }
}
fn effort_label(e: &str) -> &str {
    if e.is_empty() { "Auto" } else { e }
}
fn rate(s: &str) -> Option<f64> {
    s.parse::<f64>()
        .ok()
        .filter(|n| (0.0..=1_000_000.).contains(n))
}
impl Controller {
    pub(super) fn cycle_effort(&mut self, m: &str) {
        let a = &self.agents;
        let p = &a.composer.provider_id;
        let levels = a.levels(p, m);
        if levels.is_empty() {
            self.agents.notice = "This provider has no reasoning selector".into();
            return;
        }
        let e = a.effort(p, m);
        let next = levels.iter().position(|v| *v == e).map_or(0, |i| i + 1);
        let result = self.set_effort(m, levels.get(next).map_or("auto", String::as_str));
        self.agents.notice = result.unwrap_or_else(|e| e);
    }
    pub(super) fn set_effort(&mut self, m: &str, e: &str) -> Result<String, String> {
        let p = &self.agents.composer.provider_id;
        let mut prefs = self.agents.prefs.clone();
        let key = format!("{p}/{m}");
        let levels = self.agents.levels(p, m);
        if e == "auto" {
            prefs.efforts.remove(&key);
        } else if levels.iter().any(|v| v == e) {
            prefs.efforts.insert(key, e.into());
        } else {
            return Err(format!("Choose auto or one of {}", levels.join(", ")));
        }
        self.save_agent_preferences(prefs)?;
        Ok(format!("Reasoning · {e} for future turns with {m}"))
    }
    pub(super) fn model_rate(&mut self, args: &str) -> Result<String, String> {
        let c = &self.agents.composer;
        if c.model.is_empty() {
            return Err("Select a model first".into());
        }
        let mut prefs = self.agents.prefs.clone();
        let key = format!("{}/{}", c.provider_id, c.model);
        match args.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["reset"] => {
                prefs.rates.remove(&key);
            }
            [a, b] if rate(a).is_some() && rate(b).is_some() => {
                prefs
                    .rates
                    .insert(key.clone(), (a.to_string(), b.to_string()));
            }
            _ => {
                return Err(
                    "Use /rate INPUT OUTPUT in USD per million tokens, or /rate reset".into(),
                );
            }
        }
        self.save_agent_preferences(prefs)?;
        Ok(format!(
            "Updated {key} · Usage estimates use today's rates without discounts"
        ))
    }
}
