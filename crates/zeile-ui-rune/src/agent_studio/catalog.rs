use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelPicker {
    pub query: String,
    pub index: usize,
    pub status: BTreeMap<String, String>,
    pub defaults: BTreeMap<String, String>,
    pub focus_only: bool,
}

impl AgentStudioView {
    pub fn model_choices(&self) -> Vec<String> {
        let id = &self.composer.provider_id;
        let needle = self.catalog.query.to_lowercase();
        let mut rows = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for m in self
            .catalog
            .defaults
            .get(id)
            .into_iter()
            .chain([&self.composer.model])
            .chain(self.provider(id).into_iter().flat_map(|p| &p.models))
        {
            if !m.is_empty()
                && seen.insert(m)
                && needle
                    .split_whitespace()
                    .all(|q| m.to_lowercase().contains(q))
            {
                rows.push(m.clone())
            }
        }
        rows
    }
}

pub(super) fn model_menu(t: &Theme, v: &AgentStudioView) -> El {
    use AgentStudioCmd::*;
    let id = &v.composer.provider_id;
    let rows = v.model_choices();
    let default = v.catalog.defaults.get(id);
    let picker = &v.catalog;
    let mut m = col()
        .key("agent-model-menu")
        .w_full()
        .min_w(0.)
        .px(8.)
        .py(6.)
        .gap(3.)
        .border_sides([1., 0., 0., 0.], t.hairline);
    let hint = if picker.query.is_empty() {
        "Type to find a model".into()
    } else {
        format!("{}▏", picker.query)
    };
    m = m.child(
        row()
            .gap(6.)
            .center_y()
            .w_full()
            .child(icons::glyph("search", 13., t.accent))
            .child(
                text(hint)
                    .key("agent-model-filter")
                    .font(TextStyle::new(13., 500.))
                    .color(t.text)
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .child(button_pill(
                t,
                "agent-model-refresh",
                None,
                "Refresh".into(),
                "Ask the selected provider for its models",
                false,
                RefreshModels(false),
            ))
            .child(button_pill(
                t,
                "agent-custom-model",
                None,
                "Custom ID…".into(),
                "Use an exact model ID",
                false,
                BeginField(AgentField::Model),
            ))
            .child(button_pill(
                t,
                "agent-model-reset",
                None,
                "Reset".into(),
                "Restore the provider default for new threads",
                false,
                DefaultModel(None),
            )),
    );
    let status = picker.status.get(id).map_or("Suggestions", String::as_str);
    let current = default
        .filter(|m| !m.is_empty())
        .map_or("provider choice", String::as_str);
    m = m.child(
        small(
            format!(
                "{status}   ·   New threads: {current}   ·   {} matches",
                rows.len()
            ),
            t.muted,
        )
        .truncate(),
    );
    if !rows.is_empty() {
        let index = picker.index.min(rows.len() - 1);
        let start = index.saturating_sub(3).min(rows.len().saturating_sub(5));
        for (i, model) in rows.iter().enumerate().skip(start).take(5) {
            let selected = default == Some(model);
            let line = row()
                .w_full()
                .min_w(0.)
                .center_y()
                .gap(6.)
                .child(
                    el().grow(1.).min_w(0.).child(
                        menu_item(
                            t,
                            format!("agent-model-{model}"),
                            model.clone(),
                            if model == &v.composer.model {
                                "In use".into()
                            } else {
                                String::new()
                            },
                            i == index,
                            true,
                            SelectModel(model.clone()),
                        )
                        .help(model.clone()),
                    ),
                )
                .child(button_pill(
                    t,
                    &format!("agent-model-default-{i}"),
                    None,
                    if selected { "Default" } else { "Set default" }.into(),
                    "Remember for new threads without changing this conversation",
                    selected,
                    DefaultModel(Some(model.clone())),
                ));
            m = m.child(line);
        }
        if rows.len() > 5 {
            m = m.child(
                row()
                    .gap(6.)
                    .center_y()
                    .child(button_pill(
                        t,
                        "agent-model-prev",
                        None,
                        "Previous".into(),
                        "Previous page",
                        false,
                        MoveModel(-5),
                    ))
                    .child(small(
                        format!("{} / {}   ·   ↑ ↓   Enter to select", index + 1, rows.len()),
                        t.dim,
                    ))
                    .child(button_pill(
                        t,
                        "agent-model-next",
                        None,
                        "Next".into(),
                        "Next page",
                        false,
                        MoveModel(5),
                    )),
            );
        }
    } else {
        m = m.child(
            small(
                "No matches. Enter a custom ID or refresh after signing in.",
                t.dim,
            )
            .key("agent-model-none"),
        );
    }
    m
}
