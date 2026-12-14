use super::*;
use std::sync::mpsc::{self, Receiver};

type Reply = Result<Vec<String>, String>;
#[derive(Default)]
pub(super) struct Catalog {
    pending: BTreeMap<String, Receiver<Reply>>,
    status: BTreeMap<String, String>,
    models: BTreeMap<String, Vec<String>>,
    pub(super) query: String,
    pub(super) index: usize,
}

impl AgentStudio {
    pub(super) fn catalog_view(&self) -> zeile_ui_rune::ModelPicker {
        zeile_ui_rune::ModelPicker {
            query: self.catalog.query.clone(),
            index: self.catalog.index,
            status: self.catalog.status.clone(),
            defaults: self.prefs.models.clone(),
            focus_only: self.prefs.focus_only,
        }
    }
}

impl Controller {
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
                    let result = zeile_services::discover_agent_models(&id, path.as_deref());
                    if tx.send(result).is_ok()
                        && let Some(wake) = waker.lock().ok().and_then(|w| w.clone())
                    {
                        wake()
                    }
                });
        }
    }

    pub(crate) fn poll_agent_models(&mut self) {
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
                    Ok(models) => {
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
            }
        }
        a.set_providers(providers);
    }
}
