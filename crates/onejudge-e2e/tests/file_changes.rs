//! What a worker changed on disk, as oneharness's `files_changed` event, through
//! a whole conversation over both real oneharness entry points. Only the paid
//! harness is doubled, and its shell command really runs.
use std::ops::ControlFlow;
use std::path::Path;

use onejudge::{
    ActionEvent, Conversation, Engine, Observation, OneharnessProvider, Outcome, Settings,
    SimulatedUser, Skill,
};
use onejudge_test_doubles::{self as doubles, support};
use serde_json::json;

onejudge_test_doubles::isolate_oneharness_environment!();

/// One conversation whose worker appends a line to `notes.txt` with a shell
/// command, in a fresh repository under `root`, and the actions it streamed.
fn converse(root: &Path, spawned: bool, record: bool) -> (Outcome, Vec<ActionEvent>) {
    let dir = root.join(format!("spawned-{spawned}-recorded-{record}"));
    let worktree = dir.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(worktree.join("notes.txt"), "first\n").unwrap();
    support::git(&worktree, &["init", "-q"]);
    support::git(&worktree, &["add", "-A"]);
    support::git(&worktree, &["commit", "-q", "-m", "opening"]);
    let config = dir.join("oneharness.toml");
    std::fs::write(
        &config,
        format!(
            "harnesses = [\"claude-code\"]\nhistory = true\nhistory_dir = {:?}\n\
             history_file_changes = {record}\n[harness.claude-code]\nbin = {:?}\n",
            dir.join("history").to_str().unwrap(),
            doubles::fake_harness(),
        ),
    )
    .unwrap();
    let mut provider = OneharnessProvider::new()
        .with_worker_config(&config)
        .with_judge_config(&config);
    if spawned {
        provider = provider.with_bin(doubles::oneharness_cli());
    }
    // Unrecorded, oneharness reads nothing of the directory to wait for.
    let wait = if record { "[[await-snapshot]]" } else { "" };
    let mut actions = Vec::new();
    let mut replied = false;
    let outcome = Engine::new(&provider, Settings::new())
        .run_observing(
            &Conversation::multi_turn(
                Skill::new(
                    "notes",
                    worktree.to_str().unwrap(),
                    format!("[[reply:noted]][[shell:echo second>> notes.txt]]{wait}"),
                ),
                "add a line [[evaluate]]",
                SimulatedUser::new("review").max_turns(2),
            ),
            &mut |observation| {
                match observation {
                    Observation::Action(action) => {
                        assert!(!replied, "an action arrives while its turn is open");
                        actions.push(action.event.clone());
                    }
                    Observation::Message(_) => replied = true,
                    _ => {}
                }
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    assert!(outcome.completion_reason.is_some());
    let notes = std::fs::read_to_string(worktree.join("notes.txt")).unwrap();
    assert_eq!(notes.lines().collect::<Vec<_>>(), ["first", "second"]);
    (outcome, actions)
}

#[test]
fn a_shell_commands_file_change_streams_with_its_content_and_is_no_tool_activity() {
    let root = support::scratch_dir().join("file-changes");
    let temp = root.join("tmp");
    std::fs::create_dir_all(&temp).unwrap();
    // A temporary directory only this test's turns use, so the worker's
    // `[[await-snapshot]]` can only see its own; the one test in this binary.
    for name in ["TMPDIR", "TMP", "TEMP"] {
        std::env::set_var(name, &temp);
    }
    for spawned in [false, true] {
        let (recorded, streamed) = converse(&root, spawned, true);
        let (unrecorded, without) = converse(&root, spawned, false);

        let kinds = |events: &[ActionEvent]| -> Vec<String> {
            events.iter().map(|event| event.kind.clone()).collect()
        };
        assert_eq!(
            kinds(&streamed),
            ["tool_call", "tool_result", "files_changed"],
            "spawned: {spawned}"
        );
        assert_eq!(kinds(&without), ["tool_call", "tool_result"]);

        let change = &streamed[2];
        let input = change.input.as_ref().unwrap();
        assert_eq!(
            (&input["added"], &input["removed"], &input["files_total"]),
            (&json!(1), &json!(0), &json!(1))
        );
        assert_eq!(input["files"][0]["path"], "notes.txt");
        assert_eq!(input["files"][0]["status"], "modified");
        let diff = change.output.as_deref().unwrap();
        assert!(
            diff.contains(" first\n") && diff.contains("\n+second"),
            "{diff}"
        );

        let activity: Vec<_> = recorded.transcript.tool_events().collect();
        assert_eq!(
            activity
                .iter()
                .map(|event| event.kind.as_str())
                .collect::<Vec<_>>(),
            ["tool_call", "tool_result"]
        );
        assert_eq!(
            activity,
            unrecorded.transcript.tool_events().collect::<Vec<_>>(),
            "spawned: {spawned}"
        );
    }
}
