//! `onejudge compact`, driven as a command-line user drives it: the built
//! `onejudge` binary runs a two-turn conversation under a configured `session`,
//! then `onejudge compact` with the same config compacts each idle side, and a
//! further `onejudge run` under that session continues each side's compacted
//! fork. Both parties run through the released oneharness CLI shell; only the
//! paid harness is doubled (`onejudge-fake-harness`, filing its conversations and
//! logging every turn and compaction — see its `support/conversation.rs`).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use onejudge::{agent_session_name, supervisor_session_name};
use onejudge_test_doubles::{self as doubles, support};
use serde_json::Value;

onejudge_test_doubles::isolate_oneharness_environment!();

/// The context size every filed turn records.
const SIZE: u64 = 1000;

struct Journey {
    root: PathBuf,
    config: PathBuf,
    log: PathBuf,
}

impl Journey {
    /// A worktree, a oneharness config per party pinning claude-code to the fake
    /// harness, and `onejudge.yaml` under `session` with `thresholds`.
    fn new(name: &str, session: &str, thresholds: u64) -> Self {
        let root = support::scratch_path(&format!("compact-cli-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join("SKILL.md"), "---\nname: demo\n---\nDo it.\n").unwrap();
        let path = |name: &str| root.join(name).display().to_string();
        for who in ["worker", "judge"] {
            std::fs::write(
                root.join(format!("{who}.toml")),
                format!(
                    "harnesses = [\"claude-code:{who}\"]\nhistory_dir = {:?}\n\n\
                     [harness.claude-code]\nbin = {:?}\n\
                     [harness.claude-code.variant.{who}.env]\nONEJUDGE_FAKE_HARNESS_WHO = {who:?}\n",
                    path("history"),
                    doubles::fake_harness(),
                ),
            )
            .unwrap();
        }
        let config = root.join("onejudge.yaml");
        std::fs::write(
            &config,
            format!(
                "provider:\n  kind: oneharness\n  bin: {bin:?}\n  worker_config: {worker:?}\n  \
                 judge_config: {judge:?}\n\
                 skill: {skill:?}\n\
                 system_prompt: \"[[reply:on it]]\"\n\
                 task: \"start the job [[evaluate]] and report when the job is done\"\n\
                 session: {session}\n\
                 idle_compact:\n  agent_above_tokens: {thresholds}\n  supervisor_above_tokens: {thresholds}\n\
                 user:\n  persona: {persona:?}\n  done_when: the job is done\n  max_turns: 3\n  \
                 settle_on_noop: false\n",
                bin = doubles::oneharness_cli(),
                worker = path("worker.toml"),
                judge = path("judge.toml"),
                skill = worktree.display().to_string(),
                persona = format!(
                    "A reviewer. [[artifact-evaluator:{}]][[artifact-supervisor-turns:2]]",
                    path("evaluated.log")
                ),
            ),
        )
        .unwrap();
        let log = root.join("conversations.jsonl");
        Self { root, config, log }
    }

    /// `onejudge <verb> <config>` with `env` over the journey's own.
    fn onejudge(&self, verb: &str, env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(doubles::onejudge_cli());
        command
            .arg(verb)
            .arg(&self.config)
            .current_dir(&self.root)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config-home"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS", "1")
            .env("ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG", &self.log);
        if verb == "run" {
            command.args(["--format", "json"]);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().expect("the onejudge binary runs")
    }

    fn run(&self) {
        let ran = self.onejudge("run", &[]);
        assert_eq!(
            ran.status.code(),
            Some(0),
            "the run completed: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }

    fn compact(&self, env: &[(&str, &str)]) -> (Option<i32>, Vec<Value>) {
        let out = self.onejudge("compact", env);
        let outcomes: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "compact printed one JSON array ({e}): {}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        (out.status.code(), outcomes.as_array().unwrap().clone())
    }

    /// Every line of the double's conversation log: (side, who, resumed, token).
    fn lines(&self) -> Vec<(String, String, Option<String>, String)> {
        read_log(&self.log)
    }
}

fn read_log(log: &Path) -> Vec<(String, String, Option<String>, String)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            (
                line["side"].as_str().unwrap().to_string(),
                line["who"].as_str().unwrap_or_default().to_string(),
                line["resumed"].as_str().map(str::to_string),
                line["token"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn session_of(outcome: &Value) -> &str {
    outcome["session"].as_str().unwrap()
}

#[test]
fn compact_compacts_each_idle_side_and_the_next_run_resumes_the_forks() {
    let base = "cli-compact";
    let journey = Journey::new("compacted", base, SIZE / 2);
    journey.run();
    let before = journey.lines();
    assert_eq!(
        before.iter().filter(|line| line.0 == "worker").count(),
        2,
        "a two-turn run: {before:?}"
    );

    let (code, outcomes) = journey.compact(&[]);
    assert_eq!(code, Some(0), "{outcomes:?}");
    assert_eq!(outcomes.len(), 2, "{outcomes:?}");
    assert_eq!(outcomes[0]["side"], "agent");
    assert_eq!(session_of(&outcomes[0]), agent_session_name(base));
    assert_eq!(outcomes[1]["side"], "supervisor");
    assert_eq!(session_of(&outcomes[1]), supervisor_session_name(base));
    for outcome in &outcomes {
        assert_eq!(outcome["status"], "compacted", "{outcome}");
        assert_eq!(outcome["context_tokens"], SIZE);
        assert_eq!(outcome["threshold"], SIZE / 2);
    }

    // Each side's last turn ran under a token; the compaction forked that one.
    let last_token = |who: &str| {
        before
            .iter()
            .rev()
            .find(|line| line.1 == who && line.0 != "compact" && line.2.is_some())
            .map(|line| line.3.clone())
            .unwrap_or_else(|| panic!("{who} continued its conversation: {before:?}"))
    };
    let (worker_token, judge_token) = (last_token("worker"), last_token("judge"));
    let after = journey.lines();
    let compactions: Vec<_> = after.iter().filter(|line| line.0 == "compact").collect();
    assert_eq!(compactions.len(), 2, "one compaction per side: {after:?}");
    let fork = |token: &str| {
        compactions
            .iter()
            .find(|line| line.2.as_deref() == Some(token))
            .map(|line| line.3.clone())
            .unwrap_or_else(|| panic!("{token} was compacted: {compactions:?}"))
    };
    let (worker_fork, judge_fork) = (fork(&worker_token), fork(&judge_token));

    // A further run under the same session continues each side's fork.
    let compacted = after.len();
    journey.run();
    let next = journey.lines().split_off(compacted);
    let resumed = |who: &str| {
        next.iter()
            .find(|line| line.1 == who && line.2.is_some())
            .and_then(|line| line.2.clone())
    };
    assert_eq!(resumed("worker"), Some(worker_fork), "{next:?}");
    assert_eq!(resumed("judge"), Some(judge_fork), "{next:?}");
}

#[test]
fn compact_under_the_thresholds_compacts_nothing() {
    let journey = Journey::new("under", "cli-compact-under", SIZE * 5);
    journey.run();
    let (code, outcomes) = journey.compact(&[]);
    assert_eq!(code, Some(0), "{outcomes:?}");
    assert_eq!(outcomes.len(), 2);
    for outcome in &outcomes {
        assert_eq!(outcome["status"], "under-threshold", "{outcome}");
        assert_eq!(outcome["context_tokens"], SIZE);
    }
    assert!(
        journey.lines().iter().all(|line| line.0 != "compact"),
        "nothing was compacted"
    );
}

#[test]
fn a_refused_compaction_is_reported_failed_and_exits_one() {
    let journey = Journey::new("refused", "cli-compact-refused", SIZE / 2);
    journey.run();
    let (code, outcomes) = journey.compact(&[("ONEJUDGE_FAKE_HARNESS_COMPACT", "fail")]);
    assert_eq!(code, Some(1), "{outcomes:?}");
    assert_eq!(outcomes.len(), 2);
    for outcome in &outcomes {
        assert_eq!(outcome["status"], "failed", "{outcome}");
        assert!(
            outcome["reason"].as_str().is_some_and(|r| !r.is_empty()),
            "{outcome}"
        );
    }
}
