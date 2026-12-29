use super::*;
use rune::{TextEdit, Tx};

pub(crate) fn pasted(c: &rune::ClipboardContent) -> Option<AgentStudioCmd> {
    if !c.files().is_empty() {
        Some(AgentStudioCmd::AttachFiles(c.files().to_vec()))
    } else {
        c.image()
            .map(|img| AgentStudioCmd::PasteImage(img.png().into()))
    }
}

fn changed(s: &mut UiState) {
    let text = s.studio_ui.edit.get_mut().1.text.clone();
    s.host
        .command(UiCommand::Agent(AgentStudioCmd::ComposerEdit(text)));
}

pub(super) fn control(t: &Theme, key: &str, label: &str, active: bool) -> El {
    let look = t.look(Part::Button, None);
    el().key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .center()
        .px(7.)
        .py(4.)
        .radius(5.)
        .hover_fill(t.chrome)
        .wear(&look)
        .cursor(rune::Cursor::Pointer)
        .child(
            text(label.to_owned())
                .font(look.font(TextStyle::new(12., 600.)))
                .color(if active { t.caret } else { t.muted })
                .ink(&look),
        )
}

pub(super) fn field(t: &Theme, v: &AgentStudioView, ui: &StudioUi) -> El {
    let id = v
        .thread
        .as_ref()
        .map(|x| x.id.as_str())
        .unwrap_or(&v.draft_path);
    let mut model = ui.edit.borrow_mut();
    let source = &v.composer.text;
    if model.0 != id || model.1.text != *source {
        let focused = model.1.focused;
        *model = (id.into(), TextEdit::new(source));
        model.1.focused = focused;
    }
    let editing = model.1.focused;
    let look = t.look(Part::Input, editing.then_some(PartState::Focused));
    let input = rune::text_input(&model.1, look.font(TextStyle::new(14., 450.)))
        .key("agent-composer-text")
        .w_full()
        .min_w(0.)
        .color(t.text)
        .ink(&look)
        .no_focus_ring()
        .caret(t.caret, t.selection)
        .label("Message the agent")
        .placeholder(
            if v.thread.is_some() {
                "Reply to the agent…"
            } else {
                "Describe a task or type /help…"
            },
            t.dim,
        )
        .on_edit(rune::edit_access(|s: &mut UiState| {
            &mut s.studio_ui.edit.get_mut().1
        }))
        .on_input_change(|s: &mut UiState, _| changed(s))
        .on_input_paste(|s: &mut UiState, c, _| {
            if let Some(cmd) = pasted(c) {
                s.host.command(UiCommand::Agent(cmd));
                true
            } else {
                false
            }
        })
        .on_submit(|s: &mut UiState, _| {
            s.host.command(UiCommand::Agent(AgentStudioCmd::SendPrompt))
        })
        .on_input_key(|_: &mut UiState, event, tx| {
            if event.key == rune::Key::Escape {
                tx.blur();
                true
            } else {
                false
            }
        });
    let mut tools = row().w_full().center_y().gap(2.).flex_wrap().child(
        control(t, "agent-attach", "+ Attach", false)
            .help("Drop a file, paste a screenshot, or enter a path")
            .on_press(|s: &mut UiState| {
                s.host.command(UiCommand::Agent(AgentStudioCmd::BeginField(
                    AgentField::Attachment,
                )))
            }),
    );
    tools = tools.child(
        control(t, "agent-format", "Format", ui.formatting)
            .help("Format Markdown and preview your message")
            .preserve_focus_on_press(true)
            .on_press(|s: &mut UiState| s.studio_ui.formatting = !s.studio_ui.formatting),
    );
    if ui.formatting {
        for (key, label, prefix, suffix) in [
            ("bold", "B", "**", "**"),
            ("italic", "I", "*", "*"),
            ("code", "</>", "`", "`"),
            ("list", "• List", "- ", ""),
        ] {
            tools = tools.child(
                control(t, &format!("agent-format-{key}"), label, false)
                    .help(key)
                    .on_press(move |s: &mut UiState, tx: &mut Tx| {
                        let edit = &mut s.studio_ui.edit.get_mut().1;
                        let (start, end) = edit.range();
                        let replacement = format!("{prefix}{}{suffix}", edit.selected());
                        edit.insert(&replacement);
                        edit.set_selection(start + prefix.len(), end + prefix.len());
                        changed(s);
                        tx.focus("agent-composer-text", true);
                    }),
            );
        }
        tools = tools.child(
            control(t, "agent-preview", "Preview", ui.preview)
                .on_press(|s: &mut UiState| s.studio_ui.preview = !s.studio_ui.preview),
        );
    }
    tools = tools
        .child(
            control(t, "agent-tools", "Tools", ui.tools)
                .on_press(|s: &mut UiState| s.studio_ui.tools = !s.studio_ui.tools),
        )
        .child(
            control(t, "agent-stats", "Usage", ui.stats)
                .on_press(|s: &mut UiState| s.studio_ui.stats = !s.studio_ui.stats),
        )
        .child(el().grow(1.));
    if editing {
        tools =
            tools.child(small("Typing · Shift+Enter for a new line", t.caret).key("agent-typing"));
    }
    let mut outer = col().w_full().min_w(0.).gap(6.).px(10.).py(8.).child(tools);
    if let Some((id, raw)) = ui.copy_source.as_ref()
        && v.thread.as_ref().is_some_and(|thread| thread.id == *id)
    {
        let mut choices = row()
            .w_full()
            .flex_wrap()
            .gap(4.)
            .center_y()
            .child(small("Copy as", t.dim));
        let raw = std::rc::Rc::new(raw.clone());
        for label in ["Markdown", "Slack", "Email", "Cancel"] {
            let value = raw.clone();
            choices = choices.child(
                control(t, &format!("agent-copy-format-{label}"), label, false).on_press(
                    move |s: &mut UiState, tx: &mut Tx| {
                        if label != "Cancel" {
                            tx.copy(markdown::format_copy(&value, label));
                        }
                        s.studio_ui.copy_source = None;
                    },
                ),
            );
        }
        outer = outer.child(
            choices.child(
                small(
                    raw.lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(50)
                        .collect::<String>(),
                    t.muted,
                )
                .truncate()
                .min_w(0.),
            ),
        );
    }
    if ui.tools {
        let mut actions = row().gap(4.).flex_wrap().w_full();
        for (command, label) in [
            ("/system", "System"),
            ("/access", "Skills & MCP"),
            ("/results", "Results"),
            ("/notes", "Notes"),
            ("/threads", "Threads"),
            ("/functions", "Functions"),
            ("/brief", "Brief agent"),
            ("/help", "Commands"),
        ] {
            actions = actions.child(
                control(t, &format!("agent-{label}"), label, false).on_press(
                    move |s: &mut UiState| {
                        s.host
                            .command(UiCommand::Agent(AgentStudioCmd::Local(command.into())))
                    },
                ),
            );
        }
        if !v.peers.is_empty() {
            actions = actions.child(
                control(t, "agent-connect", "Handoff", ui.show_peer_list).on_press(
                    |s: &mut UiState| s.studio_ui.show_peer_list = !s.studio_ui.show_peer_list,
                ),
            );
        }
        outer = outer.child(actions);
        if ui.show_peer_list && !v.peers.is_empty() {
            let mut list = col()
                .key("agent-peers")
                .w_full()
                .max_h(105.)
                .scroll(ScrollSpec::default())
                .gap(3.);
            for (i, (id, name)) in v.peers.iter().enumerate() {
                let read = format!("/read {id}");
                let dest = id.clone();
                list=list.child(row().w_full().center_y().gap(4.)
                    .child(small(name.clone(),t.muted).help(id.clone()).min_w(0.).grow(1.).truncate())
                    .child(control(t,&format!("agent-read-{i}"),"Read reply",false).on_press(move|s:&mut UiState|{
                        s.studio_ui.show_peer_list=false;
                        s.host.command(UiCommand::Agent(AgentStudioCmd::Local(read.clone())));
                    }))
                    .child(control(t,&format!("agent-forward-{i}"),"Copy draft →",true).help("Copy your draft text to this thread for review. Attachments stay here.").on_press(move|s:&mut UiState|{
                        let Some(v)=s.host.agent_studio() else{return};
                        let message=format!("/message {dest} {}",v.composer.text);
                        s.studio_ui.show_peer_list=false;
                        s.host.command(UiCommand::Agent(AgentStudioCmd::Local(message)));
                    })));
            }
            outer = outer.child(list);
        }
    }
    if !v.local_result.is_empty() {
        let result = v.local_result.clone();
        outer = outer.child(
            col()
                .w_full()
                .radius(7.)
                .fill(t.chrome)
                .px(10.)
                .py(5.)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .child(small("Local result", t.muted))
                        .child(el().grow(1.))
                        .child(
                            control(t, "agent-insert-result", "Insert into draft", true).on_press(
                                move |s: &mut UiState| {
                                    s.host.command(UiCommand::Agent(AgentStudioCmd::InsertDraft(
                                        result.clone(),
                                    )))
                                },
                            ),
                        )
                        .child(control(t, "agent-dismiss-result", "Close", false).on_press(
                            |s: &mut UiState| {
                                s.host
                                    .command(UiCommand::Agent(AgentStudioCmd::Local(String::new())))
                            },
                        )),
                )
                .child(
                    col()
                        .key("agent-local-result")
                        .max_h(120.)
                        .scroll(ScrollSpec::default())
                        .w_full()
                        .child(
                            text(v.local_result.clone())
                                .font(TextStyle::new(12., 450.).mono())
                                .color(t.text)
                                .wrap()
                                .w_full(),
                        ),
                ),
        );
    }
    if !v.attachments.is_empty() {
        let mut files = row().gap(4.).flex_wrap().w_full();
        for (i, name) in v.attachments.iter().enumerate() {
            files = files.child(
                control(t, &format!("agent-remove-{i}"), &format!("{name}  ×"), true)
                    .max_w(240.)
                    .truncate()
                    .help("Remove attachment")
                    .on_press(move |s: &mut UiState| {
                        s.host
                            .command(UiCommand::Agent(AgentStudioCmd::RemoveAttachment(i)))
                    }),
            );
        }
        outer = outer.child(files);
    }
    if ui.formatting && ui.preview && !source.is_empty() {
        outer = outer.child(
            col()
                .w_full()
                .max_h(125.)
                .scroll(ScrollSpec::default())
                .child(markdown::render(
                    t,
                    source,
                    "agent-draft-preview".into(),
                    false,
                )),
        );
    }
    outer.child(
        col()
            .key("agent-composer-input")
            .w_full()
            .min_h(34.)
            .px(4.)
            .py(4.)
            .on_press(|_: &mut UiState, tx: &mut Tx| tx.focus("agent-composer-text", true))
            .child(rune::auto_grow(input, 1, 6)),
    )
}
