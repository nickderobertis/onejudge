//! The session names each party of a conversation is threaded under, held to the
//! two public functions that state them — `agent_session_name` and
//! `supervisor_session_name` — and the `agent_session` that replaces the agent
//! side's, so a later run continues an earlier run's agent conversation while its
//! supervisor starts fresh.
//!
//! A caller (oneagentgraph) writes a party's control address down from these
//! functions *before* a run starts, so what matters is that the engine threads
//! exactly the names they return: a drift between the two is an interrupt that
//! reaches no turn. Every journey drives the real engine and doubles only the
//! model — `onejudge-fake-oneharness` where the threaded `--session` must be read
//! literally off each invocation's argv, `onejudge-fake-harness` under the real
//! in-process oneharness where "continued" and "started fresh" must be decided by
//! oneharness's own session store, and the echo double for the judge-only path.
#![cfg(unix)]

use onejudge::cli::{run_plan, Config, Format};
use onejudge::{
    agent_session_name, supervisor_session_name, CommandProvider, Conversation, Engine, JudgeInput,
    OneharnessProvider, Settings, SimulatedUser, Skill,
};
use onejudge_test_doubles::{self as doubles, support};

use support::{control_store, scratch_path, use_private_session_store};

onejudge_test_doubles::isolate_oneharness_environment!();

/// The `--session` each invocation in a fake-oneharness argv log carried.
fn threaded_sessions(log: &std::path::Path) -> Vec<Option<String>> {
    std::fs::read_to_string(log)
        .expect("the party recorded its invocations")
        .split("=== argv ===\n")
        .filter(|argv| !argv.is_empty())
        .map(|argv| {
            let args: Vec<&str> = argv.lines().collect();
            args.windows(2)
                .find(|w| w[0] == "--session")
                .map(|w| w[1].to_string())
        })
        .collect()
}

#[test]
fn every_turn_of_each_party_is_threaded_under_its_published_session_name() {
    let base = "names-run";
    let agent_store = control_store("names-agent");
    let judge_store = control_store("names-judge");
    let agent_log = scratch_path("names-agent.argv");
    let judge_log = scratch_path("names-judge.argv");
    for log in [&agent_log, &judge_log] {
        let _ = std::fs::remove_file(log);
    }

    let provider = OneharnessProvider::new()
        .with_bin(doubles::fake_oneharness())
        .with_control(true);
    let engine = Engine::new(&provider, Settings::new().with_session_name(base));
    let report = engine
        .run(&Conversation::multi_turn(
            Skill::new(
                "demo",
                "/skills/demo",
                format!(
                    "[[reply:on it]][[control-store:{}]][[record-argv:{}]]",
                    agent_store.display(),
                    agent_log.display()
                ),
            ),
            "start the long job",
            SimulatedUser::new(format!(
                "A reviewer. [[control-store:{}]][[record-argv:{}]]",
                judge_store.display(),
                judge_log.display()
            ))
            .max_turns(2),
        ))
        .expect("a two-party controlled run is an ordinary run")
        .into_report(vec![]);

    let agent = threaded_sessions(&agent_log);
    let judge = threaded_sessions(&judge_log);
    assert_eq!(agent.len(), 2, "two agent turns: {agent:?}");
    assert!(!judge.is_empty(), "the supervisor was consulted");
    assert!(
        agent
            .iter()
            .all(|s| s.as_deref() == Some(agent_session_name(base).as_str())),
        "every agent turn is threaded under agent_session_name(base): {agent:?}"
    );
    assert!(
        judge
            .iter()
            .all(|s| s.as_deref() == Some(supervisor_session_name(base).as_str())),
        "every supervisor turn is threaded under supervisor_session_name(base): {judge:?}"
    );

    let control = report.control.expect("the agent side reports its address");
    assert_eq!(control.session, agent_session_name(base));
    let supervisor = report
        .supervisor_control
        .expect("the supervisor side reports its address");
    assert_eq!(supervisor.session, supervisor_session_name(base));

    let _ = std::fs::remove_dir_all(&agent_store);
    let _ = std::fs::remove_dir_all(&judge_store);
}

/// One conversation's directory: a worktree holding the skill, and the
/// oneharness config pinning `claude-code` to the fake-harness double for both
/// parties.
struct Project {
    root: std::path::PathBuf,
    worktree: std::path::PathBuf,
}

impl Project {
    fn new(name: &str) -> Self {
        let root = scratch_path(name);
        let _ = std::fs::remove_dir_all(&root);
        let worktree = root.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join("SKILL.md"), "---\nname: demo\n---\nDo it.\n").unwrap();
        std::fs::write(
            root.join("oneharness.toml"),
            format!(
                "harnesses = [\"claude-code\"]\nhistory_dir = {:?}\n\n[harness.claude-code]\nbin = {:?}\n",
                root.join("history").display().to_string(),
                doubles::fake_harness(),
            ),
        )
        .unwrap();
        Self { root, worktree }
    }

    /// Run one two-turn conversation from a run configuration under `base`,
    /// adding `extra` top-level keys, and hand back its report and the argv each
    /// party's harness was started with, per invocation.
    fn converse(
        &self,
        tag: &str,
        base: &str,
        extra: &str,
    ) -> (onejudge::Report, Vec<Vec<String>>, Vec<Vec<String>>) {
        let worker = self.root.join(format!("{tag}.worker.jsonl"));
        let judge = self.root.join(format!("{tag}.judge.jsonl"));
        let evaluated = self.root.join(format!("{tag}.evaluated.log"));
        let config = self.root.join("oneharness.toml").display().to_string();
        let yaml = format!(
            "provider:\n  kind: oneharness\n  control: true\n  worker_config: {config:?}\n  \
             judge_config: {config:?}\n\
             skill: {skill:?}\n\
             system_prompt: {system:?}\n\
             task: start the job\n\
             session: {base}\n{extra}\
             user:\n  persona: {persona:?}\n  max_turns: 3\n",
            skill = self.worktree.display().to_string(),
            system = format!("[[reply:on it]][[record-harness:{}]]", worker.display()),
            persona = format!(
                "A reviewer. [[record-harness:{}]][[artifact-evaluator:{}]][[artifact-supervisor-turns:2]]",
                judge.display(),
                evaluated.display()
            ),
        );
        let plan = Config::from_yaml(&yaml)
            .expect("the run configuration parses")
            .into_plan()
            .expect("the run configuration resolves");
        let summary = run_plan(plan, Format::Json, &mut |_| {}).expect("the conversation runs");
        (summary.report, argv_of(&worker), argv_of(&judge))
    }
}

/// The argv of every invocation a `[[record-harness:…]]` log recorded.
fn argv_of(log: &std::path::Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(log)
        .expect("the party's harness recorded its invocations")
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).unwrap();
            line["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}

/// The native session the harness was told to resume, when it was told to.
fn resumed_on(argv: &[String]) -> Option<&str> {
    argv.windows(2)
        .find(|w| w[0] == "--resume")
        .map(|w| w[1].as_str())
}

/// The session names oneharness's store holds a conversation under: the stem of
/// every `<name>.json` record anywhere beneath the store root.
fn stored_sessions(store: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                found.push(path.file_stem().unwrap().to_string_lossy().into_owned());
            }
        }
    }
    let mut found = Vec::new();
    walk(store, &mut found);
    found.sort();
    found
}

#[test]
fn a_later_run_continues_the_earlier_agent_conversation_while_its_supervisor_starts_fresh() {
    let store = use_private_session_store("names-continue");
    let project = Project::new("names-continue");

    // The first conversation opens both parties' conversations under its base.
    let (first, first_worker, first_judge) = project.converse("first", "first-run", "");
    assert_eq!(first_worker.len(), 2, "{first_worker:?}");
    assert_eq!(resumed_on(&first_worker[0]), None, "a new run starts fresh");
    assert_eq!(resumed_on(&first_judge[0]), None, "a new run starts fresh");
    let earlier = first
        .control
        .expect("a controlled run reports where its agent turn is addressed")
        .session;
    assert_eq!(earlier, agent_session_name("first-run"));
    let continued_token = resumed_on(&first_worker[1])
        .expect("the first run's second agent turn continued its own conversation")
        .to_string();
    assert_eq!(
        stored_sessions(&store),
        [
            agent_session_name("first-run"),
            supervisor_session_name("first-run")
        ],
        "the store holds one conversation per party"
    );

    // The second loads a configuration naming the session the first reported.
    let (second, second_worker, second_judge) = project.converse(
        "second",
        "second-run",
        &format!("agent_session: {earlier}\n"),
    );
    assert_eq!(second_worker.len(), 2, "{second_worker:?}");
    assert_eq!(
        resumed_on(&second_worker[0]),
        Some(continued_token.as_str()),
        "the second run's first agent turn continues the first run's conversation"
    );
    assert!(
        second_worker
            .iter()
            .all(|argv| resumed_on(argv) == Some(continued_token.as_str())),
        "every agent turn of the second run continues that conversation: {second_worker:?}"
    );
    assert_eq!(
        resumed_on(&second_judge[0]),
        None,
        "the second run's supervisor starts a new conversation"
    );
    // No agent conversation was opened under the second base: every agent turn
    // was threaded under `earlier`, and the supervisor's under the second base.
    assert_eq!(
        stored_sessions(&store),
        [
            agent_session_name("first-run"),
            supervisor_session_name("first-run"),
            supervisor_session_name("second-run"),
        ],
        "the second run threaded its agent under the earlier session, not a new one"
    );
    let control = second
        .control
        .expect("the second run reports its agent address");
    assert_eq!(control.session, earlier);
    let supervisor = second
        .supervisor_control
        .expect("the second run reports its supervisor address");
    assert_eq!(supervisor.session, supervisor_session_name("second-run"));
}

/// The `history_name` — the agent side's session, which the judge reads the
/// worker's history under — every supervisor request logged at `path` carried.
fn supervised_history_names(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("the judge recorded its requests")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|request| request["op"] == "supervisor")
        .map(|request| request["history_name"].as_str().unwrap().to_string())
        .collect()
}

fn judge_only_history_names(name: &str, settings: Settings) -> Vec<String> {
    let log = scratch_path(&format!("{name}.jsonl"));
    let _ = std::fs::remove_file(&log);
    let provider = CommandProvider::new(vec![doubles::echo_provider().to_string()]).unwrap();
    let engine = Engine::new(&provider, settings);
    let worktree = scratch_path(name);
    std::fs::create_dir_all(&worktree).unwrap();
    engine
        .judge_only(
            &Conversation::multi_turn(
                Skill::new("demo", worktree.to_str().unwrap(), ""),
                "write the plan",
                SimulatedUser::new(format!("A reviewer. [[record:{}]]", log.display()))
                    .done_when("the plan"),
            ),
            &JudgeInput::text("the plan names a rollback step"),
        )
        .expect("a judge-only run is an ordinary run");
    supervised_history_names(&log)
}

#[test]
fn the_judge_only_path_hands_the_judge_the_agent_sides_session() {
    let derived = judge_only_history_names(
        "names-judge-only-derived",
        Settings::new().with_session_name("jo-run"),
    );
    assert_eq!(derived, [agent_session_name("jo-run")]);

    let named = judge_only_history_names(
        "names-judge-only-named",
        Settings::new()
            .with_session_name("jo-run")
            .with_agent_session("earlier-run-skill"),
    );
    assert_eq!(named, ["earlier-run-skill"]);
}

#[test]
fn the_documented_names_are_the_ones_the_functions_return() {
    // docs/contract.md states each rule's string beside its function, so it is
    // held to the functions here rather than by convention.
    let contract = include_str!("../../../docs/contract.md");
    for (function, name) in [
        ("agent_session_name", agent_session_name("<base>")),
        ("supervisor_session_name", supervisor_session_name("<base>")),
    ] {
        let stated = format!("`onejudge::{function}(base)` → `{name}`");
        assert!(
            contract.contains(&stated),
            "docs/contract.md lacks {stated}"
        );
    }
    let control = include_str!("../../../docs/control.md");
    for named in [
        "onejudge::agent_session_name(base)",
        "onejudge::supervisor_session_name(base)",
        "agent_session:",
    ] {
        assert!(control.contains(named), "docs/control.md lacks {named}");
    }
}
