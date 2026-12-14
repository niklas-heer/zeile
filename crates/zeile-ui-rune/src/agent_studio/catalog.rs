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
        let terms: Vec<_> = needle.split_whitespace().collect();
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
                && (terms.is_empty() || {
                    let name = m.to_lowercase();
                    terms.iter().all(|q| name.contains(q))
                })
            {
                rows.push(m.clone())
            }
        }
        rows
    }
}

pub(super) fn model_menu(t: &Theme, v: &AgentStudioView, height: f32) -> El {
    use AgentStudioCmd::*;
    let id = &v.composer.provider_id;
    let rows = v.model_choices();
    let default = v.catalog.defaults.get(id);
    let picker = &v.catalog;
    let provider = v.provider(id).map_or(id.as_str(), |p| p.name.as_str());
    let scope = if v.thread.is_none() {
        "Default for new threads"
    } else {
        "Next turn in this thread"
    };
    let mut m = col()
        .key("agent-model-menu")
        .w_full()
        .min_w(0.)
        .px(8.)
        .py(6.)
        .gap(3.)
        .child(
            row()
                .w_full()
                .gap(5.)
                .center_y()
                .child(
                    text(format!("{provider}  ·  {scope}"))
                        .font(TextStyle::new(12., 650.))
                        .color(t.text)
                        .min_w(0.)
                        .truncate()
                        .grow(1.),
                )
                .child(
                    input::control(t, "agent-model-close", "Close", false)
                        .on_press(|s: &mut UiState| s.host.command(UiCommand::Agent(CloseMenus))),
                ),
        );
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
                "{} matches   ·   {status}   ·   New threads: {current}",
                rows.len()
            ),
            t.muted,
        )
        .truncate(),
    );
    if !rows.is_empty() {
        let index = picker.index.min(rows.len() - 1);
        let count = rows.len();
        let selected_key = format!("agent-model-row-{}", rows[index]);
        let models = std::rc::Rc::new(rows);
        let keys = models.clone();
        let current = v.composer.model.clone();
        let default = default.cloned();
        let list = col()
            .key("agent-model-list")
            .w_full()
            .growth(rune::GrowthSpec::default())
            .virtual_rows(
                count,
                31.,
                move |_: &UiState, i| {
                    std::borrow::Cow::Owned(format!("agent-model-row-{}", keys[i]))
                },
                move |s: &UiState, i| {
                    let t = &s.theme();
                    let model = &models[i];
                    let selected = default.as_ref() == Some(model);
                    row()
                        .w_full()
                        .min_w(0.)
                        .h(31.)
                        .center_y()
                        .gap(6.)
                        .child(
                            el().grow(1.).min_w(0.).child(
                                menu_item(
                                    t,
                                    format!("agent-model-{model}"),
                                    model.clone(),
                                    if *model == current {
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
                        ))
                },
            )
            .virtual_row_heights(|_: &UiState, _| 31.)
            .reveal_selected(true)
            .virtual_selected_row(Some(&selected_key));
        m = m.child(
            col()
                .key("agent-model-scroll")
                .w_full()
                .h((31. * count as f32).min((height * 0.52 - 108.).clamp(62., 372.)))
                .scroll(ScrollSpec::default())
                .child(list),
        );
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
