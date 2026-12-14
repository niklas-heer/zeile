use super::*;

impl AgentStudio {
    pub(super) fn studio_stats(&self) -> Vec<(String, String)> {
        let selected = self.thread(&self.active);
        let mut turns = 0;
        let mut reported = 0;
        let mut last = None;
        let mut input = None;
        let mut output = None;
        let mut cached = None;
        let mut tools = 0;
        let mut failed = 0;
        let add = |total: &mut Option<u64>, value: Option<u64>| {
            if let Some(n) = value {
                *total = Some(total.unwrap_or(0).saturating_add(n));
            }
        };
        for thread in self
            .threads
            .iter()
            .filter(|t| selected.is_none_or(|a| t.id == a.id))
        {
            for turn in thread.turns.iter().filter(|t| t.role == "assistant") {
                turns += 1;
                if last.is_none_or(|t: &AgentTurn| t.ts_ms <= turn.ts_ms) {
                    last = Some(turn);
                }
                tools += turn.tool_calls.len();
                failed += turn
                    .tool_calls
                    .iter()
                    .filter(|c| c.status == "failed")
                    .count();
                let u = &turn.usage;
                if u.input.is_some() || u.output.is_some() {
                    reported += 1;
                }
                add(&mut input, u.input);
                add(&mut output, u.output);
                add(&mut cached, u.cached);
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
            ("Input tokens".into(), count(input)),
            ("Output tokens".into(), count(output)),
            ("Cached reads".into(), count(cached)),
            ("Turns reporting".into(), format!("{reported} / {turns}")),
            ("Tool calls".into(), format!("{tools}")),
            ("Failed tools".into(), format!("{failed}")),
        ];
        if let Some(t) = last {
            rows.push((
                "Latest turn".into(),
                if t.duration_ms == 0 {
                    "—".into()
                } else {
                    format!("{:.1} s", t.duration_ms as f64 / 1000.)
                },
            ));
            if let Some(ms) = t.first_text_ms {
                rows.push(("First text".into(), format!("{:.2} s", ms as f64 / 1000.)));
            }
            if let Some(n) = t.usage.output
                && t.duration_ms > 0
            {
                rows.push((
                    "Output / sec".into(),
                    format!("{:.1} tok", n as f64 * 1000. / t.duration_ms as f64),
                ));
            }
        }
        rows
    }
}

/// No model IDs, titles, timestamps, custom adapter names or text in the export.
pub(crate) fn usage_report(threads: &[AgentThread]) -> crate::cli::Report {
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
    let mut groups = BTreeMap::<&str, Totals>::new();
    for thread in threads {
        let name = match thread.provider_id.as_str() {
            id @ ("claude" | "codex" | "opencode" | "pi" | "gemini" | "openai-api"
            | "anthropic-api" | "gemini-api" | "openrouter" | "ollama") => id,
            _ => "acp",
        };
        let row = groups.entry(name).or_default();
        for turn in thread.turns.iter().filter(|t| t.role == "assistant") {
            row.turns += 1;
            let u = &turn.usage;
            if u.input.is_some() || u.output.is_some() {
                row.reported += 1;
            }
            for (dest, n) in [(&mut row.input, u.input), (&mut row.output, u.output)] {
                if let Some(n) = n {
                    *dest = Some(dest.unwrap_or(0).saturating_add(n));
                }
            }
            if let Some(n) = u.output
                && turn.duration_ms > 0
            {
                row.timed_output = row.timed_output.saturating_add(n);
                row.timed_ms = row.timed_ms.saturating_add(turn.duration_ms);
            }
            if let Some(n) = turn.first_text_ms {
                row.first_count += 1;
                row.first_ms = row.first_ms.saturating_add(n);
            }
        }
    }
    let mut text = String::from("Provider   Turns reported   Input   Output   Output tokens/s");
    for (name, row) in &groups {
        let count = |v: Option<u64>| v.map_or("—".into(), |n| n.to_string());
        let rate = if row.timed_ms == 0 {
            "—".into()
        } else {
            format!(
                "{:.1}",
                row.timed_output as f64 * 1000. / row.timed_ms as f64
            )
        };
        text.push_str(&format!(
            "\n{name}   {}/{}   {}   {}   {rate}",
            row.reported,
            row.turns,
            count(row.input),
            count(row.output)
        ));
    }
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
