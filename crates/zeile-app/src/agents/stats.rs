use super::*;

fn completed(t: &&AgentTurn) -> bool {
    t.role == "assistant" && t.error.is_none() && t.duration_ms > 0
}

#[derive(Default, serde::Serialize)]
struct Totals {
    turns: u64,
    reported: u64,
    input: Option<u64>,
    output: Option<u64>,
    timed_output: u64,
    timed_ms: u64,
    first_ms: u64,
    first_count: u64,
}

impl Totals {
    fn record(&mut self, turn: &AgentTurn) {
        self.turns += 1;
        let u = &turn.usage;
        if u.input.is_some() || u.output.is_some() {
            self.reported += 1;
        }
        for (dest, n) in [(&mut self.input, u.input), (&mut self.output, u.output)] {
            if let Some(n) = n {
                *dest = Some(dest.unwrap_or(0).saturating_add(n));
            }
        }
        if let Some(n) = u.output {
            self.timed_output = self.timed_output.saturating_add(n);
            self.timed_ms = self.timed_ms.saturating_add(turn.duration_ms);
        }
        if let Some(n) = turn.first_text_ms {
            self.first_count += 1;
            self.first_ms = self.first_ms.saturating_add(n);
        }
    }
    fn speed(&self) -> Option<f64> {
        (self.timed_ms != 0).then(|| self.timed_output as f64 * 1000. / self.timed_ms as f64)
    }
}

impl AgentStudio {
    pub(super) fn studio_stats(&self) -> Vec<(String, String)> {
        let selected = self.thread(&self.active);
        let mut totals = Totals::default();
        let mut last = None;
        let mut usd = 0.;
        let mut priced = 0;
        let mut cached = None;
        let mut tools = 0;
        let mut failed = 0;
        for thread in self
            .threads
            .iter()
            .filter(|t| selected.is_none_or(|a| t.id == a.id))
        {
            for turn in thread.turns.iter().filter(completed) {
                totals.record(turn);
                if let Some(n) = self.estimate(&thread.provider_id, turn) {
                    usd += n;
                    priced += 1;
                }
                if last.is_none_or(|t: &AgentTurn| t.ts_ms <= turn.ts_ms) {
                    last = Some(turn);
                }
                if let Some(n) = turn.usage.cached {
                    cached = Some(n.saturating_add(cached.unwrap_or(0)));
                }
                tools += turn.tool_calls.len();
                failed += turn
                    .tool_calls
                    .iter()
                    .filter(|c| c.status == "failed")
                    .count();
            }
        }
        let count = |v: Option<u64>| v.map(|n| n.to_string()).unwrap_or_else(|| "—".into());
        let mut rows = vec![
            (
                "Usage".into(),
                if selected.is_some() {
                    "This thread"
                } else {
                    "All threads"
                }
                .into(),
            ),
            ("Input tokens".into(), count(totals.input)),
            ("Output tokens".into(), count(totals.output)),
            ("Cached reads".into(), count(cached)),
            (
                "Turns reporting".into(),
                format!("{} / {}", totals.reported, totals.turns),
            ),
            ("Tool calls".into(), format!("{tools}")),
            ("Failed tools".into(), format!("{failed}")),
        ];
        if selected.is_some() {
            if let Some(t) = last {
                rows.push((
                    "Latest turn".into(),
                    format!("{:.1} s", t.duration_ms as f64 / 1000.),
                ));
                if let Some(ms) = t.first_text_ms {
                    rows.push(("First text".into(), format!("{:.2} s", ms as f64 / 1000.)));
                }
                if let Some(n) = t.usage.output {
                    rows.push((
                        "Output / sec".into(),
                        format!("{:.1} tok", n as f64 * 1000. / t.duration_ms as f64),
                    ));
                }
            }
        } else {
            if totals.first_count > 0 {
                rows.push((
                    "Avg. first text".into(),
                    format!(
                        "{:.2} s",
                        totals.first_ms as f64 / totals.first_count as f64 / 1000.
                    ),
                ));
            }
            if let Some(speed) = totals.speed() {
                rows.push(("Output / sec".into(), format!("{speed:.1} tok")));
            }
        }
        if let Some(t) = last
            && !t.effort.is_empty()
        {
            rows.push(("Reasoning".into(), t.effort.clone()));
        }
        if priced > 0 {
            rows.push(("Est. USD".into(), format!("${usd:.4}")));
            rows.push((
                "At current rates".into(),
                format!("{priced}/{} turns", totals.turns),
            ));
        } else {
            rows.push(("Est. USD".into(), "No priced turns".into()));
        }
        rows
    }
}

/// No model IDs, titles, timestamps, custom adapter names or text in the export.
pub(crate) fn usage_report(threads: &[AgentThread]) -> crate::cli::Report {
    let mut groups = BTreeMap::<&str, Totals>::new();
    for thread in threads {
        let name = match thread.provider_id.as_str() {
            id @ ("claude" | "codex" | "opencode" | "pi" | "gemini" | "openai-api"
            | "anthropic-api" | "gemini-api" | "openrouter" | "ollama") => id,
            _ => "acp",
        };

        for turn in thread.turns.iter().filter(completed) {
            groups.entry(name).or_default().record(turn);
        }
    }
    let mut text = String::from("Provider   Turns reported   Input   Output   Output tokens/s");
    for (name, row) in &groups {
        let count = |v: Option<u64>| v.map_or("—".into(), |n| n.to_string());
        let rate = row
            .speed()
            .map_or_else(|| "—".into(), |speed| format!("{speed:.1}"));
        text.push_str(&format!(
            "\n{name}   {}/{}   {}   {}   {rate}",
            row.reported,
            row.turns,
            count(row.input),
            count(row.output)
        ));
    }
    text.push('\n');
    crate::cli::Report::ok(
        serde_json::json!({"schema":"zeile-agent-usage-v1","providers":groups}),
        text,
    )
}

#[test]
fn export_excludes_identifiers_and_unknown_counts() {
    let t = AgentThread {
        provider_id: "acp:private".into(),
        title: "private".into(),
        turns: vec![AgentTurn {
            role: "assistant".into(),
            text: "private".into(),
            duration_ms: 555,
            ..Default::default()
        }],
        ..Default::default()
    };
    let report = usage_report(&[t]);
    assert!(!report.json.to_string().contains("private"));
    assert!(report.json["providers"]["acp"]["input"].is_null());
    assert_eq!(report.json["providers"]["acp"]["timed_ms"], 0);
}

#[test]
fn usage_keeps_completed_turns_when_another_starts_or_fails() {
    let mut studio = AgentStudio::default();
    let turn = |duration_ms, first_text_ms, output| AgentTurn {
        role: "assistant".into(),
        duration_ms,
        first_text_ms: Some(first_text_ms),
        usage: zeile_services::AgentUsage {
            output: Some(output),
            ..Default::default()
        },
        ..Default::default()
    };
    studio.insert(AgentThread {
        id: "one".into(),
        provider_id: "codex".into(),
        turns: vec![
            turn(1000, 100, 10),
            turn(3000, 300, 90),
            AgentTurn {
                error: Some("cancelled".into()),
                ..turn(2000, 900, 20)
            },
            turn(0, 800, 50),
        ],
        ..Default::default()
    });
    let rows = |studio: &AgentStudio| {
        studio
            .studio_stats()
            .into_iter()
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(rows(&studio)["Output / sec"], "30.0 tok");
    assert_eq!(rows(&studio)["Latest turn"], "3.0 s");
    studio.active.clear();
    assert_eq!(rows(&studio)["Output / sec"], "25.0 tok");
    assert_eq!(rows(&studio)["Avg. first text"], "0.20 s");
    let report = usage_report(&studio.threads);
    let data = &report.json["providers"]["codex"];
    assert_eq!(data["turns"], 2);
    assert_eq!(data["first_ms"], 400);
    assert_eq!(data["timed_output"], 100);
}
