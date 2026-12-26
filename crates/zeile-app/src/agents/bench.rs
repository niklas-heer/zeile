//! Replays a long streamed turn through the real event path and the headless layout.
//!
//! ```sh
//! cargo test --release -p zeile-app agents::bench -- --ignored --nocapture
//! ```
//!
//! The thread store sits beside the test binary, because `/tmp` is often in memory and
//! would hide what a commit to disk costs.

use super::*;
use std::time::{Duration, Instant};
use zeile_ui_rune::{LaunchSpec, build_app};

const REPLY_BYTES: usize = 50_000;
const DELTAS: usize = 500;
const FRAME: f64 = 1.0 / 60.0;

/// Markdown shaped like an agent's reply, at least `bytes` long.
fn reply(bytes: usize) -> String {
    let mut s = String::new();
    let mut n = 0;
    while s.len() < bytes {
        n += 1;
        s.push_str(&format!(
            "## Step {n}: tighten the parser\n\n\
             The **lexer** in `src/lexer.rs` keeps *one* token of lookahead, so step {n} moves \
             the check into `Parser::next`. See [the notes](https://example.org/notes/{n}) for \
             why the previous order dropped a trailing comma.\n\n\
             - Read the token once and keep its span\n\
             - Report `Error::Eof` with the **opening** delimiter\n  \
             - including nested groups {n}\n\n\
             ```rust\nfn next(&mut self) -> Result<Token, Error> {{\n    \
             let start = self.at;\n    let token = self.lexer.next().ok_or(Error::Eof({n}))?;\n    \
             self.at = token.end;\n    Ok(token.with_start(start))\n}}\n```\n\n\
             | Case | Before | After |\n|---|---:|---:|\n| nested | {n} | 0 |\n| flat | 2 | 0 |\n\n\
             > Tests cover an unclosed group at the end of the input.\n\n"
        ));
    }
    s
}

fn deltas(text: &str) -> Vec<String> {
    let step = text.len().div_ceil(DELTAS);
    let mut out = Vec::new();
    let mut from = 0;
    while from < text.len() {
        let to = text.floor_char_boundary((from + step).min(text.len()));
        out.push(text[from..to].to_owned());
        from = to;
    }
    out
}

fn tool(n: usize, status: &str) -> AgentStreamEvent {
    AgentStreamEvent::ToolCall(AgentToolCall {
        id: format!("call-{n}"),
        name: "Bash".into(),
        summary: format!("cargo test -p parser case_{n}"),
        output: "test result: ok. 12 passed; 0 failed\n".repeat(20),
        status: status.into(),
        ..Default::default()
    })
}

struct Case {
    name: &'static str,
    open: bool,
    agents: usize,
    /// Earlier turns of the shown thread, 8 KB each.
    history: usize,
}

fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Time this thread has spent running, which other work on the machine disturbs less than
/// the clock. Zero where the system does not say.
fn on_cpu() -> Duration {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap_or_default();
    let nanos = stat.split(' ').next().and_then(|n| n.parse().ok());
    Duration::from_nanos(nanos.unwrap_or(0))
}

/// Wall and processor time of each call of one stage.
#[derive(Default)]
struct Stage(Vec<(Duration, Duration)>);

impl Stage {
    fn time<R>(&mut self, f: impl FnOnce() -> R) -> R {
        let (cpu, wall) = (on_cpu(), Instant::now());
        let out = f();
        let wall = wall.elapsed();
        self.0.push((wall, on_cpu().saturating_sub(cpu)));
        out
    }

    fn report(&self, case: &str, stage: &str) {
        let mut wall: Vec<_> = self.0.iter().map(|t| t.0).collect();
        let mut cpu: Vec<_> = self.0.iter().map(|t| t.1).collect();
        let late = &cpu[cpu.len() * 9 / 10..];
        let late = millis(late.iter().sum()) / late.len() as f64;
        let (all, busy): (Duration, Duration) = (wall.iter().sum(), cpu.iter().sum());
        wall.sort_unstable();
        cpu.sort_unstable();
        let at =
            |t: &[Duration], percent: usize| millis(t[(t.len() * percent / 100).min(t.len() - 1)]);
        eprintln!(
            "| {case} | {stage} | {:.3} | {:.3} | {:.3} | {:.0} | {:.3} | {late:.3} | {:.0} |",
            at(&wall, 50),
            at(&wall, 95),
            at(&wall, 100),
            millis(all),
            at(&cpu, 50),
            millis(busy),
        );
    }
}

fn run(case: &Case) {
    let exe = std::env::current_exe().unwrap();
    let dir = exe
        .parent()
        .unwrap()
        .join(format!("agent-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut opts = crate::controller::ControllerOptions::isolated(&dir);
    opts.agent_threads_path = Some(dir.join("private/threads.db"));
    let mut c = Controller::new(opts);
    let code = dir.join("main.rs");
    std::fs::write(
        &code,
        "fn main() {\n    println!(\"hello\");\n}\n".repeat(400),
    )
    .unwrap();
    c.open_path(&code).unwrap();
    c.agents.set_providers(crate::scenes::demo_providers());
    let past = reply(8_000);
    for n in (0..case.agents).rev() {
        let id = format!("t{n}");
        let mut turns = Vec::new();
        for h in 0..if n == 0 { case.history } else { 0 } {
            for (role, text) in [("user", "Go on"), ("assistant", past.as_str())] {
                turns.push(AgentTurn {
                    id: format!("{id}-{role}-{h}"),
                    role: role.into(),
                    text: text.into(),
                    duration_ms: 900,
                    ..Default::default()
                });
            }
        }
        c.agents.insert(AgentThread {
            id: id.clone(),
            title: format!("Agent {n}"),
            project_name: "parser".into(),
            project_path: dir.clone(),
            provider_id: "claude".into(),
            turns,
            ..Default::default()
        });
        c.start_studio_turn(id, "Tighten the parser".into(), vec![]);
    }
    if case.open {
        c.open_agent_studio();
    }
    let mut rt = build_app(Box::new(c), LaunchSpec::default())
        .headless_runtime((1280.0, 800.0), Default::default());
    for _ in 0..30 {
        rt.frame(FRAME);
    }

    let text = reply(REPLY_BYTES);
    let (mut apply, mut frames) = (Stage::default(), Stage::default());
    let mut calls = 0;
    let deltas = deltas(&text);
    let last = deltas.len() - 1;
    for (n, delta) in deltas.into_iter().enumerate() {
        let mut events = vec![AgentStreamEvent::Delta(delta)];
        if n % 10 == 9 {
            events.push(tool(calls, "running"));
            events.push(tool(calls, "done"));
            calls += 1;
        }
        if n == last {
            events.push(AgentStreamEvent::Completed { duration_ms: 9_000 });
        }
        for event in events {
            let batch: Vec<_> = (0..case.agents)
                .map(|n| (format!("t{n}"), event.clone()))
                .collect();
            rt.update(|s, _| {
                let c = s.host_as_mut::<Controller>().unwrap();
                apply.time(|| c.apply_agent_batch(batch));
            });
            frames.time(|| rt.frame(FRAME));
        }
    }
    apply.report(case.name, "events");
    frames.report(case.name, "layout");
    let c = rt.state.host_as::<Controller>().unwrap();
    assert_eq!(
        c.agents.thread("t0").unwrap().turns.last().unwrap().text,
        text
    );
    drop(rt);
    let saved = AgentThreadStore::read_threads(&dir.join("private/threads.db")).unwrap();
    for t in &saved {
        let last = t.turns.last().unwrap();
        assert!(
            last.text == text,
            "{} is saved: {} of {} bytes, {:?}",
            t.id,
            last.text.len(),
            text.len(),
            t.status
        );
    }
    assert_eq!(saved.len(), case.agents);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "a measurement, run in release"]
fn replay_a_long_turn() {
    eprintln!(
        "| ms per call | stage | median | p95 | max | total | cpu median | cpu last tenth | cpu total |"
    );
    eprintln!("|---|---|---:|---:|---:|---:|---:|---:|---:|");
    let only = std::env::var("ZEILE_BENCH").unwrap_or_default();
    for case in [
        Case {
            name: "open",
            open: true,
            agents: 1,
            history: 0,
        },
        Case {
            name: "open, 4 agents, 40 past turns",
            open: true,
            agents: 4,
            history: 40,
        },
        Case {
            name: "hidden, 4 agents",
            open: false,
            agents: 4,
            history: 0,
        },
    ] {
        if case.name.contains(&only) {
            run(&case);
        }
    }
}
