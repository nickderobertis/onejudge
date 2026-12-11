//! Compacting each side of an idle conversation, driven as a host drives it: a
//! real two-party conversation through `cli::Plan` and the observing run driver,
//! with `plan.idle_compaction().run(..)` called from the sink at the supervisor's
//! close that precedes the second worker turn — the idle point between turns.
//!
//! Only the paid harness is doubled: `onejudge-fake-harness` files each turn's
//! conversation where Claude Code files its own (`ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS`),
//! reports a context size, answers `/compact` on a fork, and logs every filed turn
//! and compaction to `ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG` — whose, which side,
//! the token it resumed and the token it ran under. Everything between is real:
//! the engine, oneharness's session store, `session context` and `compact`.
#![cfg(unix)]

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use oneharness_core::io::context::{session_context, ContextRequest};
use onejudge::cli::{run_plan_observing_reporting_failure, Config, Plan, RunSummary};
use onejudge::{
    agent_session_name, supervisor_session_name, CompactionSide, CompactionStatus, IdleCompact,
    Observation, Role, SideCompaction, SpawnContext, SpawnHook,
};
use onejudge_test_doubles::{self as doubles, support};

onejudge_test_doubles::isolate_oneharness_environment!();

/// The context size every filed turn records unless a journey names another.
const SIZE: u64 = 1000;

/// One conversation's world: a worktree, the session store, Claude Code's
/// config directory, and a oneharness config per party, each selecting the fake
/// harness under a variant whose environment names who it is.
struct Sandbox {
    root: PathBuf,
    worktree: PathBuf,
}

/// One line of the double's conversation log.
#[derive(Debug, Clone)]
struct Line {
    who: Option<String>,
    side: String,
    resumed: Option<String>,
    token: String,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = support::scratch_path(&format!("idle-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join("SKILL.md"), "---\nname: demo\n---\nDo it.\n").unwrap();
        // Safe: nextest runs every test in a process of its own.
        support::use_private_session_store(&format!("idle-{name}"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config-home"));
        std::env::set_var("CLAUDE_CONFIG_DIR", root.join("claude"));
        std::env::set_var("ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS", "1");
        let sandbox = Self { root, worktree };
        sandbox.harness_config("worker");
        sandbox.harness_config("judge");
        sandbox
    }

    /// `<who>.toml`: claude-code pinned to the fake harness under the variant
    /// `<who>`, whose environment names `who` on every log line.
    fn harness_config(&self, who: &str) -> String {
        let path = self.root.join(format!("{who}.toml"));
        std::fs::write(
            &path,
            format!(
                "harnesses = [\"claude-code:{who}\"]\nhistory_dir = {:?}\n\n\
                 [harness.claude-code]\nbin = {:?}\n\
                 [harness.claude-code.variant.{who}.env]\nONEJUDGE_FAKE_HARNESS_WHO = {who:?}\n",
                self.root.join("history").display().to_string(),
                doubles::fake_harness(),
            ),
        )
        .unwrap();
        path.display().to_string()
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).display().to_string()
    }

    /// A two-party run configuration under `base`: `provider` (YAML lines at the
    /// provider's indentation), a supervisor that continues once and then
    /// completes, and `extra` top-level keys.
    fn yaml(&self, base: &str, provider: &str, extra: &str) -> String {
        format!(
            "provider:\n{provider}\
             skill: {skill:?}\n\
             system_prompt: \"[[reply:on it]]\"\n\
             task: \"start the job [[evaluate]] and report when the job is done\"\n\
             session: {base}\n{extra}\
             user:\n  persona: {persona:?}\n  done_when: the job is done\n  max_turns: 3\n  settle_on_noop: false\n",
            skill = self.worktree.display().to_string(),
            persona = format!(
                "A reviewer. [[artifact-evaluator:{}]][[artifact-supervisor-turns:2]][[record-harness:{}]]",
                self.path(&format!("{base}.evaluated.log")),
                self.path(&format!("{base}.judge-argv.jsonl"))
            ),
        )
    }

    /// The bare `oneharness` provider both parties run on.
    fn bare(&self) -> String {
        format!(
            "  kind: oneharness\n  worker_config: {:?}\n  judge_config: {:?}\n",
            self.path("worker.toml"),
            self.path("judge.toml")
        )
    }

    fn plan(&self, yaml: &str) -> Plan {
        Config::from_yaml(yaml)
            .expect("the run configuration parses")
            .into_plan()
            .expect("the run configuration resolves")
    }

    /// Point the double's conversation log at a file of `tag`'s own.
    fn log_to(&self, tag: &str) -> PathBuf {
        let log = self.root.join(format!("{tag}.conversations.jsonl"));
        let _ = std::fs::remove_file(&log);
        std::env::set_var("ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG", &log);
        log
    }

    /// The token oneharness's store binds `session` to, read as `session
    /// context` reads it.
    fn stored_token(&self, session: &str, config: &str) -> Option<String> {
        session_context(
            &ContextRequest {
                cwd: self.worktree.clone(),
                session: session.to_string(),
                session_dir: None,
            },
            &[PathBuf::from(config)],
            false,
        )
        .expect("session context answers")
        .token
    }
}

fn lines(log: &Path) -> Vec<Line> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            Line {
                who: value["who"].as_str().map(str::to_string),
                side: value["side"].as_str().unwrap().to_string(),
                resumed: value["resumed"].as_str().map(str::to_string),
                token: value["token"].as_str().unwrap().to_string(),
            }
        })
        .collect()
}

fn of_side<'a>(lines: &'a [Line], side: &str) -> Vec<&'a Line> {
    lines.iter().filter(|line| line.side == side).collect()
}

/// What decides a run: whether it completed, hit its cap, its verdict on the
/// bar, and how many worker turns it took.
fn decided(summary: &RunSummary) -> (bool, bool, Option<bool>, usize) {
    (
        summary.completed,
        summary.hit_max_turns,
        summary.done_when.as_ref().map(|done| done.satisfied),
        summary
            .report
            .transcript
            .messages
            .iter()
            .filter(|message| message.role == Role::Assistant)
            .count(),
    )
}

/// Drive `plan`, calling `at_idle` at the close of the first supervisor turn —
/// the idle point before the second worker turn — with the plan's handle.
fn converse(
    plan: Plan,
    mut at_idle: impl FnMut(&onejudge::IdleCompaction) -> Vec<SideCompaction>,
) -> (RunSummary, Option<Vec<SideCompaction>>) {
    let handle = plan.idle_compaction();
    let mut outcomes = None;
    let summary = run_plan_observing_reporting_failure(plan, &mut |observation| {
        if let Observation::TurnClosed(closed) = observation {
            if closed.role == Role::User && outcomes.is_none() {
                outcomes = Some(at_idle(&handle));
            }
        }
        ControlFlow::Continue(())
    })
    .unwrap_or_else(|failure| panic!("the conversation runs: {}", failure.error));
    (summary, outcomes)
}

fn compact_now(handle: &onejudge::IdleCompaction) -> Vec<SideCompaction> {
    handle.run(&AtomicBool::new(false))
}

/// The same conversation under `base` with no `idle_compact`: the outcome a
/// compacted run must match.
fn baseline(sandbox: &Sandbox, base: &str, provider: &str) -> (bool, bool, Option<bool>, usize) {
    sandbox.log_to(&format!("{base}-baseline"));
    let plan = sandbox.plan(&sandbox.yaml(base, provider, ""));
    assert!(!plan.idle_compaction().is_configured());
    decided(&converse(plan, compact_now).0)
}

fn thresholds(agent: Option<u64>, supervisor: Option<u64>) -> String {
    let mut yaml = "idle_compact:\n".to_string();
    if let Some(agent) = agent {
        yaml.push_str(&format!("  agent_above_tokens: {agent}\n"));
    }
    if let Some(supervisor) = supervisor {
        yaml.push_str(&format!("  supervisor_above_tokens: {supervisor}\n"));
    }
    yaml
}

/// The idle compactions of a two-party conversation with `agent` / `supervisor`
/// thresholds, its conversation log, and its decided outcome.
struct Compacted {
    outcomes: Vec<SideCompaction>,
    log: Vec<Line>,
    decided: (bool, bool, Option<bool>, usize),
}

fn compacted(
    sandbox: &Sandbox,
    base: &str,
    agent: Option<u64>,
    supervisor: Option<u64>,
) -> Compacted {
    let log = sandbox.log_to(base);
    let plan = sandbox.plan(&sandbox.yaml(base, &sandbox.bare(), &thresholds(agent, supervisor)));
    assert!(plan.idle_compaction().is_configured());
    let (summary, outcomes) = converse(plan, compact_now);
    Compacted {
        outcomes: outcomes.expect("the supervisor closed a turn before the second worker turn"),
        log: lines(&log),
        decided: decided(&summary),
    }
}

/// The token each side's first turn opened: the worker's and the supervisor's.
fn first_tokens(log: &[Line]) -> (String, String) {
    let worker = of_side(log, "worker")[0];
    let judge = of_side(log, "judge")[0];
    assert_eq!(worker.resumed, None, "the first worker turn starts fresh");
    assert_eq!(
        judge.resumed, None,
        "the first supervisor turn starts fresh"
    );
    (worker.token.clone(), judge.token.clone())
}

fn assert_compacted(outcome: &SideCompaction, side: CompactionSide, session: &str) {
    assert_eq!(outcome.side, side, "{outcome:?}");
    assert_eq!(outcome.status, CompactionStatus::Compacted, "{outcome:?}");
    assert_eq!(outcome.session.as_deref(), Some(session), "{outcome:?}");
    assert_eq!(outcome.context_tokens, Some(SIZE), "{outcome:?}");
    assert_eq!(outcome.context_tokens_after, Some(SIZE / 10), "{outcome:?}");
    assert_eq!(outcome.reason, None, "{outcome:?}");
}

/// The fork the one compaction of `token` produced.
fn fork_of(log: &[Line], token: &str) -> String {
    let compactions: Vec<_> = of_side(log, "compact")
        .into_iter()
        .filter(|line| line.resumed.as_deref() == Some(token))
        .collect();
    assert_eq!(compactions.len(), 1, "one compaction of {token}: {log:?}");
    compactions[0].token.clone()
}

#[test]
fn each_side_is_compacted_at_the_idle_point_and_its_next_turn_resumes_the_fork() {
    let sandbox = Sandbox::new("both");
    let base = "idle-both";
    let run = compacted(&sandbox, base, Some(SIZE / 2), Some(SIZE / 2));

    let [agent, supervisor] = <[_; 2]>::try_from(run.outcomes).unwrap();
    assert_compacted(&agent, CompactionSide::Agent, &agent_session_name(base));
    assert_eq!(agent.threshold, Some(SIZE / 2));
    assert_eq!(agent.judge, None);
    assert_compacted(
        &supervisor,
        CompactionSide::Supervisor,
        &supervisor_session_name(base),
    );
    assert_eq!(supervisor.judge, None);

    let (worker_token, judge_token) = first_tokens(&run.log);
    assert_eq!(
        of_side(&run.log, "compact").len(),
        2,
        "exactly one compaction per side: {:?}",
        run.log
    );
    let worker_fork = fork_of(&run.log, &worker_token);
    let judge_fork = fork_of(&run.log, &judge_token);
    let workers = of_side(&run.log, "worker");
    assert_eq!(workers.len(), 2, "{workers:?}");
    assert_eq!(
        workers[1].resumed.as_deref(),
        Some(worker_fork.as_str()),
        "the second worker turn resumed the agent's compacted fork"
    );
    assert!(
        of_side(&run.log, "judge")
            .iter()
            .any(|line| line.resumed.as_deref() == Some(judge_fork.as_str())),
        "the second supervisor turn resumed the supervisor's compacted fork: {:?}",
        run.log
    );
    // The same session names now continue the forks.
    assert_eq!(
        sandbox.stored_token(&agent_session_name(base), &sandbox.path("worker.toml")),
        Some(worker_fork)
    );
    assert_eq!(
        sandbox.stored_token(&supervisor_session_name(base), &sandbox.path("judge.toml")),
        Some(judge_fork)
    );

    assert_eq!(
        run.decided,
        baseline(&sandbox, "idle-both-plain", &sandbox.bare()),
        "compacting changed nothing about the run's outcome"
    );
    assert!(
        run.decided.0,
        "the conversation completed: {:?}",
        run.decided
    );
}

#[test]
fn each_harness_judge_of_a_panel_is_compacted_under_its_own_session_and_config() {
    let sandbox = Sandbox::new("panel");
    let base = "idle-panel";
    let alpha = sandbox.harness_config("alpha");
    let beta = sandbox.harness_config("beta");
    let provider = format!(
        "  kind: split\n  skill:\n    kind: oneharness\n    worker_config: {worker:?}\n  judges:\n\
         \x20   - label: alpha\n      kind: oneharness\n      judge_config: {alpha:?}\n\
         \x20   - label: beta\n      kind: oneharness\n      judge_config: {beta:?}\n\
         \x20   - label: cmd\n      kind: command\n      command: [{echo:?}, \"[[supervisor-complete:fine]]\"]\n",
        worker = sandbox.path("worker.toml"),
        echo = doubles::echo_provider(),
    );
    let log = sandbox.log_to(base);
    let plan = sandbox.plan(&sandbox.yaml(base, &provider, &thresholds(Some(500), Some(500))));
    let (summary, outcomes) = converse(plan, compact_now);
    let outcomes = outcomes.unwrap();
    let log = lines(&log);
    assert!(
        summary.completed,
        "the panel's conversation completed: {:?}",
        decided(&summary)
    );

    assert_eq!(outcomes.len(), 4, "{outcomes:?}");
    assert_eq!(outcomes[0].side, CompactionSide::Agent);
    assert_eq!(outcomes[0].status, CompactionStatus::Compacted);
    for (outcome, label) in outcomes[1..3].iter().zip(["alpha", "beta"]) {
        let session = format!("{}-{label}", supervisor_session_name(base));
        assert_compacted(outcome, CompactionSide::Supervisor, &session);
        assert_eq!(outcome.judge.as_deref(), Some(label));
        // Run under that judge's own config list: the variant environment the
        // double ran the compaction under names it.
        let first = log
            .iter()
            .find(|line| line.side == "judge" && line.who.as_deref() == Some(label))
            .expect("the judge took a turn");
        let compaction = of_side(&log, "compact")
            .into_iter()
            .find(|line| line.resumed.as_deref() == Some(first.token.as_str()))
            .expect("the judge's conversation was compacted");
        assert_eq!(compaction.who.as_deref(), Some(label), "{compaction:?}");
        assert!(
            log.iter().any(|line| line.who.as_deref() == Some(label)
                && line.resumed.as_deref() == Some(compaction.token.as_str())),
            "{label}'s next turn resumed its own fork: {log:?}"
        );
    }
    let command = &outcomes[3];
    assert_eq!(command.side, CompactionSide::Supervisor);
    assert_eq!(command.status, CompactionStatus::Skipped);
    assert_eq!(command.judge.as_deref(), Some("cmd"));
    assert_eq!(command.session, None);
    assert!(command.reason.as_deref().is_some_and(|r| !r.is_empty()));
    assert_eq!(of_side(&log, "compact").len(), 3, "{log:?}");
}

/// Records the operation of every process offered to it.
#[derive(Default)]
struct Offered(Mutex<Vec<String>>);

impl SpawnHook for Offered {
    fn spawning(
        &self,
        _command: &mut std::process::Command,
        context: &SpawnContext<'_>,
    ) -> std::io::Result<()> {
        self.0.lock().unwrap().push(context.op.to_string());
        Ok(())
    }
}

fn offered(hook: &Offered, op: &str) -> usize {
    hook.0
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| *seen == op)
        .count()
}

/// The bare provider, spawning the released oneharness CLI shell.
fn spawned(sandbox: &Sandbox) -> String {
    format!("{}  bin: {:?}\n", sandbox.bare(), doubles::oneharness_cli())
}

#[test]
fn a_spawned_seam_compacts_through_the_named_oneharness_offering_each_process_to_the_hook() {
    let sandbox = Sandbox::new("spawned");
    let base = "idle-spawned";
    let log = sandbox.log_to(base);
    let hook = Arc::new(Offered::default());
    let plan = sandbox
        .plan(&sandbox.yaml(base, &spawned(&sandbox), &thresholds(Some(500), Some(500))))
        .with_spawn_hook(hook.clone());
    let (summary, outcomes) = converse(plan, compact_now);
    let [agent, supervisor] = <[_; 2]>::try_from(outcomes.unwrap()).unwrap();
    let log = lines(&log);
    assert!(summary.completed);

    assert_compacted(&agent, CompactionSide::Agent, &agent_session_name(base));
    assert_compacted(
        &supervisor,
        CompactionSide::Supervisor,
        &supervisor_session_name(base),
    );
    let (worker_token, judge_token) = first_tokens(&log);
    let worker_fork = fork_of(&log, &worker_token);
    let judge_fork = fork_of(&log, &judge_token);
    assert_eq!(
        of_side(&log, "worker")[1].resumed.as_deref(),
        Some(worker_fork.as_str())
    );
    assert!(of_side(&log, "judge")
        .iter()
        .any(|line| line.resumed.as_deref() == Some(judge_fork.as_str())));
    assert_eq!(offered(&hook, "session-context"), 2, "{:?}", hook.0);
    assert_eq!(offered(&hook, "compact"), 2, "{:?}", hook.0);
}

#[test]
fn a_side_under_its_threshold_is_left_alone() {
    let sandbox = Sandbox::new("under");
    let run = compacted(&sandbox, "idle-under", Some(SIZE * 5), Some(SIZE * 5));
    for outcome in &run.outcomes {
        assert_eq!(
            outcome.status,
            CompactionStatus::UnderThreshold,
            "{outcome:?}"
        );
        assert_eq!(outcome.context_tokens, Some(SIZE));
        assert_eq!(outcome.reason, None);
    }
    assert!(of_side(&run.log, "compact").is_empty(), "{:?}", run.log);
    assert_eq!(
        run.decided,
        baseline(&sandbox, "idle-under-plain", &sandbox.bare())
    );
}

#[test]
fn a_side_at_exactly_its_threshold_is_not_compacted() {
    let sandbox = Sandbox::new("equal");
    let run = compacted(&sandbox, "idle-equal", Some(SIZE), Some(SIZE));
    assert!(run
        .outcomes
        .iter()
        .all(|outcome| outcome.status == CompactionStatus::UnderThreshold));
    assert!(of_side(&run.log, "compact").is_empty(), "{:?}", run.log);
    let (worker_token, _) = first_tokens(&run.log);
    assert_eq!(
        of_side(&run.log, "worker")[1].resumed.as_deref(),
        Some(worker_token.as_str())
    );
}

#[test]
fn a_refused_compaction_is_failed_and_the_next_turn_continues_the_original() {
    let sandbox = Sandbox::new("refused");
    std::env::set_var("ONEJUDGE_FAKE_HARNESS_COMPACT", "fail");
    let run = compacted(&sandbox, "idle-refused", Some(500), Some(500));
    for outcome in &run.outcomes {
        assert_eq!(outcome.status, CompactionStatus::Failed, "{outcome:?}");
        assert!(outcome.reason.as_deref().is_some_and(|r| !r.is_empty()));
        assert_eq!(outcome.context_tokens, Some(SIZE));
    }
    let (worker_token, judge_token) = first_tokens(&run.log);
    assert_eq!(
        of_side(&run.log, "worker")[1].resumed.as_deref(),
        Some(worker_token.as_str()),
        "the next worker turn ran on the original token"
    );
    assert!(of_side(&run.log, "judge")
        .iter()
        .any(|line| line.resumed.as_deref() == Some(judge_token.as_str())));
    assert_eq!(
        run.decided,
        baseline(&sandbox, "idle-refused-plain", &sandbox.bare())
    );
}

#[test]
fn a_conversation_whose_context_cannot_be_read_is_unread() {
    let sandbox = Sandbox::new("unread");
    // The harness files nothing, so the session names a conversation that is
    // not where `session context` looks for it.
    std::env::remove_var("ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS");
    let run = compacted(&sandbox, "idle-unread", Some(500), Some(500));
    for outcome in &run.outcomes {
        assert_eq!(outcome.status, CompactionStatus::Unread, "{outcome:?}");
        assert!(outcome.reason.as_deref().is_some_and(|r| !r.is_empty()));
    }
    assert_eq!(
        run.decided,
        baseline(&sandbox, "idle-unread-plain", &sandbox.bare())
    );
}

#[test]
fn a_resumable_conversation_of_unknown_size_is_never_compacted() {
    let sandbox = Sandbox::new("unknown");
    std::env::set_var("ONEJUDGE_FAKE_HARNESS_CONTEXT_TOKENS", "none");
    let run = compacted(&sandbox, "idle-unknown", Some(500), Some(500));
    for outcome in &run.outcomes {
        assert_eq!(outcome.status, CompactionStatus::UnknownSize, "{outcome:?}");
        assert_eq!(outcome.context_tokens, None);
        assert!(outcome.reason.as_deref().is_some_and(|r| !r.is_empty()));
    }
    assert!(of_side(&run.log, "compact").is_empty(), "{:?}", run.log);
    assert_eq!(
        run.decided,
        baseline(&sandbox, "idle-unknown-plain", &sandbox.bare())
    );
}

#[test]
fn a_cancelled_compaction_leaves_the_original_and_no_process_behind() {
    let sandbox = Sandbox::new("cancelled");
    let gate = sandbox.root.join("compaction.gate");
    std::env::set_var(
        "ONEJUDGE_FAKE_HARNESS_COMPACT",
        format!("hold:{}", gate.display()),
    );
    let base = "idle-cancelled";
    let log = sandbox.log_to(base);
    let plan =
        sandbox.plan(&sandbox.yaml(base, &sandbox.bare(), &thresholds(Some(500), Some(500))));
    let mut held = None;
    let (summary, outcomes) = converse(plan, |handle| {
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let running = scope.spawn(|| handle.run(&cancel));
            support::await_path(&gate, "the compaction never reached the gate");
            held = Some(
                std::fs::read_to_string(&gate)
                    .unwrap()
                    .trim()
                    .parse::<u32>()
                    .unwrap(),
            );
            cancel.store(true, Ordering::SeqCst);
            running.join().unwrap()
        })
    });
    let [agent, supervisor] = <[_; 2]>::try_from(outcomes.unwrap()).unwrap();
    assert_eq!(agent.status, CompactionStatus::Cancelled, "{agent:?}");
    assert_eq!(
        agent.session.as_deref(),
        Some(agent_session_name(base).as_str())
    );
    assert_eq!(
        supervisor.status,
        CompactionStatus::Cancelled,
        "{supervisor:?}"
    );
    assert!(supervisor
        .reason
        .as_deref()
        .is_some_and(|r| r.contains("before")));
    let held = held.unwrap();
    assert!(
        !support::process_exists(held),
        "the held compaction (pid {held}) outlived its cancel"
    );

    let log = lines(&log);
    let (worker_token, _) = first_tokens(&log);
    assert_eq!(
        of_side(&log, "worker")[1].resumed.as_deref(),
        Some(worker_token.as_str()),
        "the next worker turn continued the original conversation"
    );
    assert_eq!(
        sandbox.stored_token(&agent_session_name(base), &sandbox.path("worker.toml")),
        Some(worker_token)
    );
    std::env::remove_var("ONEJUDGE_FAKE_HARNESS_COMPACT");
    assert_eq!(
        decided(&summary),
        baseline(&sandbox, "idle-cancelled-plain", &sandbox.bare())
    );
}

#[test]
fn a_plan_with_no_idle_compact_invokes_neither_verb() {
    let sandbox = Sandbox::new("unset");
    let base = "idle-unset";
    let log = sandbox.log_to(base);
    let hook = Arc::new(Offered::default());
    let plan = sandbox
        .plan(&sandbox.yaml(base, &spawned(&sandbox), ""))
        .with_spawn_hook(hook.clone());
    assert!(!plan.idle_compaction().is_configured());
    let (summary, outcomes) = converse(plan, compact_now);
    assert_eq!(outcomes, Some(Vec::new()));
    assert!(summary.completed);
    assert!(of_side(&lines(&log), "compact").is_empty());
    assert_eq!(offered(&hook, "session-context"), 0, "{:?}", hook.0);
    assert_eq!(offered(&hook, "compact"), 0, "{:?}", hook.0);
}

#[test]
fn only_the_side_over_its_own_threshold_compacts() {
    let sandbox = Sandbox::new("per-side");

    // Agent over its threshold, supervisor under its own.
    let run = compacted(&sandbox, "idle-agent-over", Some(SIZE - 1), Some(SIZE * 2));
    assert_eq!(run.outcomes[0].status, CompactionStatus::Compacted);
    assert_eq!(run.outcomes[1].status, CompactionStatus::UnderThreshold);
    let (worker_token, judge_token) = first_tokens(&run.log);
    fork_of(&run.log, &worker_token);
    assert_eq!(of_side(&run.log, "compact").len(), 1, "{:?}", run.log);
    assert!(of_side(&run.log, "judge")
        .iter()
        .any(|line| line.resumed.as_deref() == Some(judge_token.as_str())));

    // Supervisor over its threshold, agent under its own.
    let run = compacted(
        &sandbox,
        "idle-supervisor-over",
        Some(SIZE * 2),
        Some(SIZE - 1),
    );
    assert_eq!(run.outcomes[0].status, CompactionStatus::UnderThreshold);
    assert_eq!(run.outcomes[1].status, CompactionStatus::Compacted);
    let (worker_token, judge_token) = first_tokens(&run.log);
    fork_of(&run.log, &judge_token);
    assert_eq!(of_side(&run.log, "compact").len(), 1, "{:?}", run.log);
    assert_eq!(
        of_side(&run.log, "worker")[1].resumed.as_deref(),
        Some(worker_token.as_str())
    );
}

#[test]
fn only_a_configured_side_is_ever_compacted() {
    let sandbox = Sandbox::new("one-side");

    let run = compacted(&sandbox, "idle-agent-only", Some(500), None);
    assert_eq!(run.outcomes.len(), 1, "{:?}", run.outcomes);
    assert_eq!(run.outcomes[0].side, CompactionSide::Agent);
    assert_eq!(run.outcomes[0].status, CompactionStatus::Compacted);
    let (worker_token, judge_token) = first_tokens(&run.log);
    fork_of(&run.log, &worker_token);
    assert_eq!(of_side(&run.log, "compact").len(), 1);
    assert!(of_side(&run.log, "judge")
        .iter()
        .any(|line| line.resumed.as_deref() == Some(judge_token.as_str())));

    let run = compacted(&sandbox, "idle-supervisor-only", None, Some(500));
    assert_eq!(run.outcomes.len(), 1, "{:?}", run.outcomes);
    assert_eq!(run.outcomes[0].side, CompactionSide::Supervisor);
    assert_eq!(run.outcomes[0].status, CompactionStatus::Compacted);
    let (worker_token, judge_token) = first_tokens(&run.log);
    fork_of(&run.log, &judge_token);
    assert_eq!(of_side(&run.log, "compact").len(), 1);
    assert_eq!(
        of_side(&run.log, "worker")[1].resumed.as_deref(),
        Some(worker_token.as_str())
    );
}

#[test]
fn an_llmlint_judge_side_is_skipped_and_the_run_is_unchanged() {
    let sandbox = Sandbox::new("llmlint");
    std::env::set_var(
        "ONEJUDGE_FAKE_LLMLINT_ARGV",
        sandbox.root.join("llmlint-argv.jsonl"),
    );
    let provider = format!(
        "  kind: split\n  skill:\n    kind: oneharness\n    worker_config: {worker:?}\n  judge:\n\
         \x20   kind: llmlint\n    bin: {llmlint:?}\n",
        worker = sandbox.path("worker.toml"),
        llmlint = doubles::fake_llmlint(),
    );
    let base = "idle-llmlint";
    sandbox.log_to(base);
    let plan = sandbox.plan(&sandbox.yaml(base, &provider, &thresholds(None, Some(500))));
    let (summary, outcomes) = converse(plan, compact_now);
    let [supervisor] = <[_; 1]>::try_from(outcomes.unwrap()).unwrap();
    assert_eq!(supervisor.side, CompactionSide::Supervisor);
    assert_eq!(
        supervisor.status,
        CompactionStatus::Skipped,
        "{supervisor:?}"
    );
    assert_eq!(supervisor.session, None);
    assert!(supervisor
        .reason
        .as_deref()
        .is_some_and(|r| r.contains("llmlint")));
    assert_eq!(
        decided(&summary),
        baseline(&sandbox, "idle-llmlint-plain", &provider)
    );
}

#[test]
fn the_config_carries_idle_compact_into_the_plans_settings() {
    let read = |extra: &str| Config::from_yaml(&format!("task: x\n{extra}"));
    let settings = |extra: &str| read(extra).unwrap().into_plan().unwrap().settings;
    let tokens = std::num::NonZeroU64::new;

    assert_eq!(
        settings("idle_compact:\n  agent_above_tokens: 7\n").idle_compact,
        IdleCompact {
            agent_above_tokens: tokens(7),
            supervisor_above_tokens: None,
        }
    );
    assert_eq!(
        settings("idle_compact:\n  supervisor_above_tokens: 9\n").idle_compact,
        IdleCompact {
            agent_above_tokens: None,
            supervisor_above_tokens: tokens(9),
        }
    );
    assert_eq!(
        settings("idle_compact:\n  agent_above_tokens: 7\n  supervisor_above_tokens: 9\n")
            .idle_compact,
        IdleCompact {
            agent_above_tokens: tokens(7),
            supervisor_above_tokens: tokens(9),
        }
    );

    for key in ["agent_above_tokens", "supervisor_above_tokens"] {
        let err = read(&format!("idle_compact:\n  {key}: 0\n"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(&format!("idle_compact.{key}")), "{err}");
    }
    let err = read("idle_compact:\n  agent_above: 7\n")
        .unwrap_err()
        .to_string();
    assert!(err.contains("`agent_above`"), "{err}");

    // No `idle_compact`: the settings are today's, and nothing is configured.
    let plan = read("").unwrap().into_plan().unwrap();
    assert_eq!(plan.settings.idle_compact, IdleCompact::default());
    assert_eq!(
        format!("{:?}", plan.settings),
        format!("{:?}", onejudge::Settings::new())
    );
    assert!(!plan.idle_compaction().is_configured());
}
