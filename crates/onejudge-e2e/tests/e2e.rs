//! End-to-end journeys that drive the real [`Engine`] across a **real subprocess
//! boundary**. Nothing here is mocked: `CommandProvider` and `OneharnessProvider`
//! are pointed at the deterministic test-double binaries (`onejudge-echo-provider`
//! and `onejudge-fake-oneharness`), so the argument encoding, subprocess spawn,
//! JSON-lines / report protocols, converse loop, session threading, events
//! rendering, and verdict parsing all run for real — the only faked thing is the
//! model, exactly as a consumer would fake it.
//!
//! The doubles are the `onejudge-test-doubles` crate's bins, built by the
//! `onejudge-test-doubles:build` target this project's `test` depends on, so these
//! journeys always run in the gate — they are never `#[ignore]`-d out.

use std::ops::ControlFlow;

use onejudge::{
    CommandProvider, Conversation, Decision, Engine, EvidenceContext, JudgeDecision, JudgeEntry,
    JudgeKind, JudgePanel, JudgeQuery, JudgeValue, JudgedTurn, LlmlintProvider, NamedVerdict,
    Observation, OneharnessProvider, Provider, ProviderErrorKind, Role, Settings, SimulatedUser,
    Skill, SplitProvider, ToolQuery, Usage, SCHEMA_VERSION,
};

use onejudge_test_doubles::{self as doubles, support};

use support::{
    assert_profile_is_detached, await_path, descendant_handle, descendant_is_running, scratch_path,
};
#[cfg(unix)]
use support::{kill_group, process_exists, OwnedProcessGroups};

onejudge_test_doubles::isolate_oneharness_environment!();

/// A [`CommandProvider`] pointed at the built echo test double.
fn echo() -> CommandProvider {
    CommandProvider::new(vec![doubles::echo_provider().to_string()]).unwrap()
}

/// An [`OneharnessProvider`] pointed at the built fake-oneharness test double.
fn fake_oneharness() -> OneharnessProvider {
    OneharnessProvider::new().with_bin(doubles::fake_oneharness())
}

fn settings() -> Settings {
    Settings::new()
}

fn skill_with(instructions: &str) -> Skill {
    Skill::new("demo", "/skills/demo", instructions)
}

#[test]
fn single_turn_echoes_and_reports_usage() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("Be helpful."), "hi"))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(outcome.transcript.messages[1].content, "echo: hi");
    assert!(outcome.usage.is_some(), "usage should be aggregated");
}

#[test]
fn multi_turn_runs_to_max_turns() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let user = SimulatedUser::new("A patient tester.").max_turns(3);
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "start",
            user,
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 3);
    let user_turns = outcome
        .transcript
        .messages
        .iter()
        .filter(|m| m.role == onejudge::Role::User)
        .count();
    assert!(user_turns >= 2);
}

#[test]
fn unified_supervisor_is_one_subprocess_invocation_per_nonterminal_turn() {
    let path =
        std::env::temp_dir().join(format!("onejudge-supervisor-count-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let persona = format!("A tester. [[count:{}]]", path.display());
    let outcome = Engine::new(&echo(), settings())
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "start",
            SimulatedUser::new(persona).max_turns(3),
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 3);
    let calls = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        calls.lines().count(),
        2,
        "each of the two nonterminal turns gets exactly one supervisor process"
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_no_op_supervisor_loop_settles_the_run_on_the_work_it_has() {
    // The no-op half of the supervisor-loop defect, and the one that cost whole
    // turn budgets: the supervisor's answer is a perfectly valid `continue` every
    // time, so nothing here is malformed — but it asks for nothing, the worker does
    // nothing, and the pair repeats. One measured dispatch was re-prompted 137
    // times to its cap this way, delivering nothing after the work was already
    // done.
    let count = std::env::temp_dir().join(format!(
        "onejudge-noop-supervisor-count-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&count);
    let persona = format!("[[supervisor-noop]] [[count:{}]]", count.display());
    // The event marker rides the *task*, not the instructions, so exactly the first
    // turn records a command — the released dispatch whose work must survive.
    let outcome = Engine::new(&echo(), settings())
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "release the dispatch [[event:git push]]",
            SimulatedUser::new(persona).max_turns(40),
        ))
        .expect("the run settles rather than failing");

    assert_eq!(
        outcome.transcript.assistant_turns(),
        1 + onejudge::NOOP_SETTLE_LIMIT as usize,
        "the work turn, then exactly the no-ops it takes to decide — not the cap"
    );
    assert_eq!(
        outcome.transcript.messages[1].content,
        "echo: release the dispatch [[event:git push]]"
    );
    assert_eq!(outcome.transcript.messages[1].events.len(), 1);
    assert!(
        outcome.completion_reason.is_none(),
        "settling is not completing"
    );
    let settled = outcome.settled_reason.clone().expect("a settle reason");
    assert!(settled.contains("no-op exchanges"), "{settled}");
    // The settling turn spends no further supervisor call.
    let asked = std::fs::read_to_string(&count).unwrap();
    assert_eq!(asked.lines().count() as u32, onejudge::NOOP_SETTLE_LIMIT);
    std::fs::remove_file(&count).unwrap();
}

#[test]
fn a_conversation_that_declares_quiet_its_contract_is_driven_to_its_cap_instead() {
    // The same repeated quiet exchange, twice through the real loop, differing only
    // in `settle_on_noop` — because a long-lived observer told to answer with one
    // fixed short sentence while it finds nothing satisfies the whole no-op
    // signature by construction, and settling it silently ends a watch that was
    // still working. Opting out does not unbound the loop: the turn cap ends it.
    const CAP: u32 = 5;
    let persona = "[[supervisor-noop]]".to_string();

    let settling = Engine::new(&echo(), settings())
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "watch the run",
            SimulatedUser::new(persona.clone()).max_turns(CAP),
        ))
        .expect("the default run settles rather than failing");
    assert_eq!(
        settling.transcript.assistant_turns(),
        1 + onejudge::NOOP_SETTLE_LIMIT as usize,
        "the default settles before the cap"
    );
    let settled = settling.settled_reason.clone().expect("a settle reason");
    assert!(settled.contains("no-op exchanges"), "{settled}");

    let watching = Engine::new(&echo(), settings().with_settle_on_noop(false))
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "watch the run",
            SimulatedUser::new(persona).max_turns(CAP),
        ))
        .expect("an opted-out run is driven, not failed");
    assert_eq!(
        watching.transcript.assistant_turns(),
        CAP as usize,
        "the observer goes on being driven, and the turn cap is still the bound"
    );
    assert!(
        watching.settled_reason.is_none(),
        "the cap ended this run, not the no-op streak: {:?}",
        watching.settled_reason
    );
    assert!(watching.completion_reason.is_none());
}

#[test]
fn a_supervisor_with_no_next_instruction_settles_the_run_instead_of_killing_it() {
    // A supervisor that judges the work incomplete and then produces no message
    // used to abort the dispatch through the `CommandProvider` seam, destroying
    // every turn of finished work with it. It is now re-asked, and — since this
    // double answers the same way every time — the run settles on what it has.
    let count = std::env::temp_dir().join(format!(
        "onejudge-settled-supervisor-count-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&count);
    let persona = format!("[[malformed-supervisor]] [[count:{}]]", count.display());
    let outcome = Engine::new(&echo(), settings())
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "start",
            SimulatedUser::new(persona).max_turns(4),
        ))
        .expect("the run settles rather than failing");

    assert_eq!(
        outcome.transcript.assistant_turns(),
        1,
        "the work the run did is kept"
    );
    assert_eq!(outcome.transcript.messages[1].content, "echo: start");
    assert!(
        outcome.completion_reason.is_none(),
        "settling is not completing"
    );
    let settled = outcome.settled_reason.clone().expect("a settle reason");
    assert!(settled.contains("no next instruction"), "{settled}");
    let attempts = std::fs::read_to_string(&count).unwrap();
    assert_eq!(
        attempts.lines().count() as u32,
        onejudge::SUPERVISOR_REASK_LIMIT + 1,
        "the supervisor is re-asked a bounded number of times"
    );
    // A blank `message` never reaches the worker as a user turn.
    assert!(outcome
        .transcript
        .messages
        .iter()
        .all(|m| !m.content.trim().is_empty()));
    std::fs::remove_file(&count).unwrap();
}

#[test]
fn done_when_reads_tool_events_and_stops_early() {
    // The skill runs `git commit` on its first turn; the done_when judge sees that
    // event in the transcript and ends the conversation after one turn — proving
    // a tool event reaches the judge's transcript end to end.
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let user = SimulatedUser::new("A tester.")
        .done_when("git commit")
        .max_turns(9);
    let skill = skill_with("Commit the change. [[event:git commit -m fix]]");
    let outcome = engine
        .run(&Conversation::multi_turn(skill, "please commit", user))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 1);
}

#[test]
fn skill_done_flag_ends_a_multi_turn_conversation() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let user = SimulatedUser::new("A tester.").max_turns(5);
    let skill = skill_with("Finish immediately. [[done]]");
    let outcome = engine
        .run(&Conversation::multi_turn(skill, "go", user))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 1);
}

#[test]
fn simulated_user_stop_ends_the_conversation() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let user = SimulatedUser::new("A tester who is done. [[stop]]").max_turns(5);
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "go",
            user,
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(
        outcome.transcript.messages.last().unwrap().role,
        onejudge::Role::Assistant
    );
    assert!(outcome.completion_reason.is_some());
}

#[test]
fn events_backed_query_reads_what_the_skill_did() {
    // A query over the skill's tool events is answered from the transcript itself:
    // no judge call, and no mock or spy standing in for one.
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("Commit it. [[event:git commit -m fix]]");
    let outcome = engine
        .run(&Conversation::single_turn(skill, "commit"))
        .unwrap();
    let t = &outcome.transcript;
    assert!(t.did(&ToolQuery::tool("bash").with_input_contains("git commit")));
    assert_eq!(t.count_tool_events(&ToolQuery::tool("bash")), 1);
    assert!(!t.did(&ToolQuery::tool("edit_file")));
}

#[test]
fn judge_boolean_can_reason_over_tool_events() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("Commit it. [[event:git commit -m fix]]");
    let outcome = engine
        .run(&Conversation::single_turn(skill, "commit"))
        .unwrap();
    let hit = engine
        .judge_boolean("git commit", &outcome.transcript)
        .unwrap();
    assert_eq!(hit.value, JudgeValue::Bool(true));
    let miss = engine
        .judge_boolean("deploy to production", &outcome.transcript)
        .unwrap();
    assert_eq!(miss.value, JudgeValue::Bool(false));
}

#[test]
fn judge_numeric_scores_on_the_scale() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("Be warm."),
            "welcome aboard",
        ))
        .unwrap();
    let high = engine
        .judge_numeric("welcome", 1.0, 5.0, &outcome.transcript)
        .unwrap();
    assert_eq!(high.value, JudgeValue::Number(5.0));
    let low = engine
        .judge_numeric("furious", 1.0, 5.0, &outcome.transcript)
        .unwrap();
    assert_eq!(low.value, JudgeValue::Number(1.0));
}

#[test]
fn streaming_sink_break_short_circuits_the_run() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("Commit it. [[event:git commit -m fix]]");
    let user = SimulatedUser::new("A tester.").max_turns(9);
    let mut seen = 0;
    let outcome = engine
        .run_streaming(
            &Conversation::multi_turn(skill, "commit", user),
            &mut |_ev| {
                seen += 1;
                ControlFlow::Break(())
            },
        )
        .unwrap();
    assert!(outcome.stopped_early);
    assert_eq!(seen, 1);
    assert_eq!(outcome.transcript.assistant_turns(), 1);
}

#[test]
fn command_provider_spawn_failure_is_classified() {
    let provider = CommandProvider::new(vec!["onejudge-no-such-binary-zzz".into()]).unwrap();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(skill_with("x"), "hi"))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Spawn));
}

#[test]
fn command_provider_empty_output_is_a_protocol_error() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("produce nothing [[emit-empty]]");
    let err = engine
        .run(&Conversation::single_turn(skill, "hi"))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
}

#[test]
fn command_provider_empty_assessment_is_a_protocol_error() {
    // A parsed-but-empty assessment reply is rejected as a classified protocol
    // error — the `assess` op's counterpart to empty output.
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("Be helpful."), "hi"))
        .unwrap();
    let err = engine
        .assess(
            "summarize follow-up work [[assess-empty]]",
            &outcome.transcript,
        )
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
}

#[test]
fn command_provider_non_zero_exit_is_a_protocol_error() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("fail hard [[emit-exit]]");
    let err = engine
        .run(&Conversation::single_turn(skill, "hi"))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
}

#[test]
fn command_provider_rejects_a_wrong_typed_verdict() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("Be helpful."), "hi"))
        .unwrap();
    // `[[wrong-type]]` makes the double return a number for a boolean query.
    let err = engine
        .judge_boolean("[[wrong-type]] greeting", &outcome.transcript)
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
    let err = engine
        .judge_numeric("[[wrong-type]] score", 1.0, 5.0, &outcome.transcript)
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
}

#[test]
fn command_provider_rejects_a_wrong_protocol_reply() {
    // Point the JSON-lines CommandProvider at `oneharness run` (the fake), which
    // speaks a different protocol: its report has no `message` field, so the
    // response fails to parse and surfaces as a classified protocol error rather
    // than a silent empty turn.
    let provider = CommandProvider::new(vec![
        doubles::fake_oneharness().to_string(),
        "run".to_string(),
    ])
    .unwrap();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(skill_with("x"), "hi"))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
}

#[test]
fn oneharness_respond_parses_text_usage_and_events() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("[[reply:hello there]] [[event:git commit -m fix]]");
    let outcome = engine.run(&Conversation::single_turn(skill, "go")).unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "hello there");
    assert_eq!(
        outcome
            .transcript
            .count_tool_events(&ToolQuery::tool("bash")),
        1
    );
    // Prompt-cache counts flow from the oneharness report through OneharnessUsage
    // into the aggregated usage (a single respond call, so no summing to reason
    // about).
    let usage = outcome.usage.expect("usage aggregated");
    assert_eq!(usage.cache_read_tokens, Some(7));
    assert_eq!(usage.cache_write_tokens, Some(2));
}

#[test]
fn a_turn_that_reported_no_text_replies_empty_never_the_harnesss_raw_output() {
    // The measured cascade this guards. A codex app-server turn returned an
    // `agentMessage` whose text was empty on 26 of 26 consecutive turns; the reply
    // path substituted the harness process's raw output, so the whole JSON-RPC dump
    // became the assistant's message and the next prompt re-inlined it. Nothing
    // model-authored was ever in it. Across the real subprocess boundary the reply
    // must be empty and the raw output must reach nothing.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("[[no-text]]"), "go"))
        .expect("a completed turn that said nothing is not a failed turn");
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(outcome.transcript.messages[1].content, "");
    assert!(
        !outcome
            .transcript
            .messages
            .iter()
            .any(|m| m.content.contains("jsonrpc")),
        "the harness's raw process output must not reach the transcript"
    );

    // The judge side reads the same reply, and its own emptiness guard is still the
    // loud error it always was — not a dump of the harness's protocol framing.
    let err = engine
        .assess("summarize follow-up work [[no-text]]", &outcome.transcript)
        .unwrap_err();
    let message = err.to_string();
    assert!(message.contains("empty assessment"), "{message}");
    assert!(!message.contains("jsonrpc"), "{message}");
}

#[test]
fn oneharness_multi_turn_drives_the_simulated_user() {
    // A multi-turn run on a session-capable platform exercises the simulated-user
    // call and the session-threaded judge side of OneharnessProvider.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("mt"));
    let user = SimulatedUser::new("A patient tester.").max_turns(2);
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:ok]]"),
            "start",
            user,
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 2);
}

#[test]
fn a_re_asked_supervisor_recovers_the_run_on_the_prompt_seam() {
    // The judge side is a real subprocess here, so this proves the *prompt* the
    // re-ask sends: the double withholds its next instruction until the ask
    // carries the correction naming what was unusable about the last answer.
    let provider = fake_oneharness();
    let outcome = Engine::new(&provider, settings().with_session_name("reask"))
        .run(&Conversation::multi_turn(
            skill_with("[[reply:on it]]"),
            "start",
            SimulatedUser::new("A strict reviewer. [[supervisor-silent-once]]").max_turns(2),
        ))
        .unwrap();
    assert_eq!(
        outcome.transcript.assistant_turns(),
        2,
        "the corrected instruction drove another turn"
    );
    assert!(outcome.settled_reason.is_none(), "the run did not settle");
    assert!(outcome
        .transcript
        .messages
        .iter()
        .any(|m| m.content == "Run the integration suite too."));
}

#[test]
fn a_mock_harness_selection_reaches_the_spawned_oneharness_argv() {
    // The deterministic-harness passthrough, asserted against the argv a real
    // subprocess was really spawned with: the double mirrors `oneharness run`'s flag
    // contract (an unrecognized flag exits non-zero) and replies with the
    // `--mock-harness` ids it was given. This is what makes an acceptance proof free
    // instead of billing a model or being skipped.
    let provider = fake_oneharness().with_mock_harness("claude-code");
    let outcome = Engine::new(&provider, settings())
        .run(&Conversation::single_turn(
            skill_with("[[echo-mock-harness]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "claude-code");

    // Repeatable, in order, one flag per id.
    let both = fake_oneharness()
        .with_mock_harness("claude-code")
        .with_mock_harness("codex");
    let outcome = Engine::new(&both, settings())
        .run(&Conversation::single_turn(
            skill_with("[[echo-mock-harness]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "claude-code,codex");

    // And an ordinary run still passes none, so nothing about it changes.
    let outcome = Engine::new(&fake_oneharness(), settings())
        .run(&Conversation::single_turn(
            skill_with("[[echo-mock-harness]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "none");
}

#[test]
fn a_supervisor_that_stays_silent_settles_the_run_on_the_prompt_seam() {
    // The no-next-instruction settle policy on the prompt seam: a judge that
    // never names a next instruction ends the run on the work it has instead of
    // destroying it.
    let provider = fake_oneharness();
    let outcome = Engine::new(&provider, settings().with_session_name("settle"))
        .run(&Conversation::multi_turn(
            skill_with("[[reply:committed the fix]]"),
            "start",
            SimulatedUser::new("A strict reviewer. [[supervisor-silent]]").max_turns(4),
        ))
        .expect("the run settles rather than failing");
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(
        outcome.transcript.messages[1].content, "committed the fix",
        "the work the agent did is kept"
    );
    assert!(outcome.completion_reason.is_none());
    let settled = outcome.settled_reason.expect("a settle reason");
    assert!(settled.contains("no next instruction"), "{settled}");
    assert!(settled.contains("cannot say what comes next"), "{settled}");
}

/// How many judge-side invocations a run paid for, off the telemetry it reports
/// — the only way a re-ask bound is provable rather than asserted.
fn judge_invocations(telemetry: &onejudge::Telemetry) -> usize {
    telemetry
        .attribution
        .iter()
        .filter(|record| record.role == onejudge::TelemetryRole::Judge)
        .count()
}

#[test]
fn a_supervisor_that_argues_in_prose_is_re_asked_and_then_decides() {
    // The measured defect: a supervisor answered with a substantive paragraph
    // instead of an object, and the member died on the shape of the turn — over a
    // finished, committed tree, recorded as a `protocol` failure. Here the judge
    // side is a real subprocess reporting the turn `ok`, and the double withholds
    // its decision until the re-ask carries the correction naming what was
    // unusable and the shape required, so a build that failed on sight, or
    // re-asked the identical question, never gets the decision.
    let judge_log = support::scratch_path("prose-once-judge-prompts");
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("prose-once"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:committed the fix]]"),
            "start",
            SimulatedUser::new(format!(
                "A strict reviewer. [[supervisor-prose-once]][[record-prompt:{}]]",
                judge_log.display()
            ))
            .max_turns(2),
        ))
        .expect("a supervisor that wrote prose is re-asked, not fatal");
    assert_eq!(
        outcome.transcript.assistant_turns(),
        2,
        "the corrected decision drove another turn"
    );
    assert!(outcome.settled_reason.is_none(), "the run did not settle");
    assert!(outcome
        .transcript
        .messages
        .iter()
        .any(|m| m.content == "Fix the stale anchor in docs/cli.md."));
    let prompts = std::fs::read_to_string(&judge_log).unwrap();
    assert_eq!(
        prompts
            .matches(onejudge::SUPERVISOR_UNPARSED_NOTE.trim())
            .count(),
        1,
        "exactly one re-ask, carrying the correction: {prompts}"
    );
    // Both invocations are on the run's cost: usage and attribution.
    let telemetry = outcome
        .telemetry
        .as_ref()
        .expect("a run reports its telemetry");
    assert_eq!(
        judge_invocations(telemetry),
        2,
        "the first ask and its re-ask; the cap ended the run before a third"
    );
    std::fs::remove_file(&judge_log).unwrap();
}

#[test]
fn a_supervisor_that_never_parses_settles_the_run_bounded() {
    // The bound, and the ending when it is spent: the run keeps the work, and the
    // reason says this case — not a transport failure (the harness delivered every
    // turn) and not a supervisor with nothing to say — and carries the paragraph
    // the supervisor kept writing, which is the argument that was never read.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("prose"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:committed the fix]]"),
            "start",
            SimulatedUser::new("A strict reviewer. [[supervisor-prose]]").max_turns(4),
        ))
        .expect("the run settles rather than failing");
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(
        outcome.transcript.messages[1].content, "committed the fix",
        "the work the agent did is kept"
    );
    assert!(outcome.completion_reason.is_none());
    let settled = outcome.settled_reason.clone().expect("a settle reason");
    assert!(settled.contains("did not parse"), "{settled}");
    assert!(settled.contains("not a JSON object"), "{settled}");
    assert!(
        settled.contains("the documentation check has one failure"),
        "the supervisor's argument is carried: {settled}"
    );
    assert!(
        !settled.contains("no next instruction"),
        "distinguishable from a silent supervisor: {settled}"
    );
    let telemetry = outcome
        .telemetry
        .as_ref()
        .expect("a run reports its telemetry");
    assert_eq!(
        judge_invocations(telemetry),
        onejudge::SUPERVISOR_REASK_LIMIT as usize + 1,
        "one ask plus the bounded re-asks, then the run settles"
    );
}

#[test]
fn a_supervisor_process_failure_is_still_fatal_on_its_first_occurrence() {
    // The contrast the re-ask policy must keep: a judge side whose *process*
    // fails is a broken provider, and asking it again would only hide that. One
    // invocation, then the run fails, classified.
    let judge_log = support::scratch_path("supervisor-exit-judge-prompts");
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("sup-exit"));
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:committed the fix]]"),
            "start",
            SimulatedUser::new(format!(
                "A strict reviewer. [[supervisor-exit]][[record-prompt:{}]]",
                judge_log.display()
            ))
            .max_turns(4),
        ))
        .expect_err("a supervisor transport failure is fatal, not re-asked");
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
    // A process that exited non-zero reported nothing, so the invocation count is
    // read off what the subprocess was handed rather than off telemetry.
    let prompts = std::fs::read_to_string(&judge_log).unwrap();
    assert_eq!(
        prompts.matches("=== end of prompt ===").count(),
        1,
        "a transport failure is not asked again: {prompts}"
    );
    std::fs::remove_file(&judge_log).unwrap();
}

#[test]
fn oneharness_process_failure_is_a_protocol_error() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(
            skill_with("[[proc-exit]]"),
            "go",
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
}

/// The `supervisor` frames a recording echo judge was sent, in order.
fn supervisor_frames(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|request| request["op"] == "supervisor")
        .collect()
}

/// `worker` judged by a command judge recording to the returned log that
/// completes on a lost turn, running a skill whose instructions are `system` with
/// every `{later}` replaced by a `[[later:…]]` marker of this journey's own.
fn judged_lost_turns(
    name: &str,
    worker: OneharnessProvider,
    system: &str,
) -> (
    SplitProvider<OneharnessProvider, CommandProvider>,
    Skill,
    std::path::PathBuf,
) {
    let later = scratch_path(&format!("{name}.later"));
    let log = scratch_path(&format!("{name}.jsonl"));
    let split = SplitProvider::new(
        worker,
        echo_with(&[
            &format!("[[record:{}]]", log.display()),
            "[[supervisor-complete-on-lost:the lost turn was reported]]",
        ]),
    );
    let skill = skill_with(&system.replace("{later}", &format!("[[later:{}]]", later.display())));
    (split, skill, log)
}

fn reviewed(skill: Skill) -> Conversation {
    Conversation::multi_turn(
        skill,
        "go",
        SimulatedUser::new("A tester.")
            .done_when("never said")
            .max_turns(4),
    )
}

fn frame_turns(log: &std::path::Path) -> Vec<serde_json::Value> {
    supervisor_frames(log)
        .iter()
        .map(|frame| frame["turn"].clone())
        .collect()
}

#[test]
fn a_lost_turn_after_a_taken_one_is_reported_with_its_own_cause() {
    // The second turn's oneharness dies before it reports, so it recorded no
    // invocation of its own: the judge is told the failure's own kind and no
    // harness, never the first turn's `ok` on `codex:primary`. Driven both
    // unobserved and under an observer that never stops, which see the same.
    for observed in [false, true] {
        let (split, skill, log) = judged_lost_turns(
            &format!("lost-own-cause-{observed}"),
            fake_oneharness(),
            "[[harness:codex:primary]]{later}[[proc-exit]]",
        );
        let engine = Engine::new(&split, settings());
        let mut seen = Vec::new();
        let outcome = if observed {
            engine.run_observing(&reviewed(skill), &mut |observation| {
                if let Observation::TurnOpened(opened) = observation {
                    seen.push((opened.turn, opened.role, opened.instruction.to_string()));
                }
                ControlFlow::Continue(())
            })
        } else {
            engine.run(&reviewed(skill))
        }
        .unwrap();
        assert_eq!(
            outcome.completion_reason.as_deref(),
            Some("the lost turn was reported")
        );
        assert_eq!(
            frame_turns(&log),
            [
                serde_json::json!({"outcome": "taken"}),
                serde_json::json!({"outcome": "lost", "cause": "protocol"}),
            ],
            "observed: {observed}"
        );
        if observed {
            // The recovery turn opens like any supervisor turn, answering no reply.
            assert_eq!(
                seen.last(),
                Some(&(2, Role::User, String::new())),
                "{seen:?}"
            );
        }
    }
}

#[test]
fn a_cancelled_turn_its_observer_did_not_stop_reaches_the_judge_with_its_own_cause() {
    // A cancellation that is not the run's shutdown — oneharness reports the turn
    // `cancelled` while the observer keeps going — is a lost turn like any other,
    // told with the cancelled candidate's own cause and harness, never the first
    // turn's `ok` on `codex:primary`.
    let (split, skill, log) = judged_lost_turns(
        "lost-cancelled",
        fake_oneharness(),
        "[[harness:codex:primary]]{later}[[harness:claude-code:backup]][[status:cancelled]]",
    );
    let outcome = Engine::new(&split, settings())
        .run_observing(&reviewed(skill), &mut |_| ControlFlow::Continue(()))
        .unwrap();
    assert_eq!(
        outcome.completion_reason.as_deref(),
        Some("the lost turn was reported")
    );
    assert_eq!(
        frame_turns(&log),
        [
            serde_json::json!({"outcome": "taken"}),
            serde_json::json!({"outcome": "lost", "cause": "cancelled", "harness": "claude-code:backup"}),
        ]
    );
}

#[cfg(unix)]
#[test]
fn a_turn_torn_down_because_its_member_is_stopping_is_not_put_to_the_judge_as_lost() {
    // The real shutdown, in order: the worker's turn is live and silent (its
    // oneharness holds before writing a byte), its member is condemned — the
    // observer will answer stop from now on — and the member's group is killed,
    // exactly as an embedder reaps a member it is stopping. The turn fails of the
    // kill, and the judge is never told it was lost.
    let hold = scratch_path("lost-while-stopping.never");
    let holding = scratch_path("lost-while-stopping.argv");
    let groups = std::sync::Arc::new(OwnedProcessGroups::default());
    let (split, skill, log) = judged_lost_turns(
        "lost-while-stopping",
        fake_oneharness().with_spawn_hook(groups.clone()),
        &format!(
            "[[record-argv:{}]][[hold:{}]]",
            holding.display(),
            hold.display()
        ),
    );
    let stopping = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let member = std::thread::spawn({
        let (groups, stopping) = (groups.clone(), stopping.clone());
        move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let group = loop {
                if let Some(group) = groups.groups.lock().unwrap().first().copied() {
                    break group;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the worker's turn never started"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            // Written immediately before the hold: the turn is live and silent.
            await_path(&holding, "the worker's turn never reached its hold");
            stopping.store(true, std::sync::atomic::Ordering::SeqCst);
            kill_group(group);
        }
    });
    let err = Engine::new(&split, settings())
        .run_observing(&reviewed(skill), &mut |_| {
            if stopping.load(std::sync::atomic::Ordering::SeqCst) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_err();
    member.join().unwrap();
    assert!(
        !hold.exists(),
        "the turn was released rather than torn down"
    );
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol), "{err}");
    assert!(
        frame_turns(&log).is_empty(),
        "{:?}",
        supervisor_frames(&log)
    );
}

#[test]
fn oneharness_empty_assessment_is_a_provider_error() {
    // An empty assessment reply from the judge side surfaces as a provider error
    // rather than a silent empty result, exercised across the real subprocess.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("[[reply:ok]]"), "go"))
        .unwrap();
    let err = engine
        .assess(
            "summarize follow-up work [[assess-empty]]",
            &outcome.transcript,
        )
        .unwrap_err();
    assert!(err.to_string().contains("empty assessment"));
}

#[test]
fn oneharness_failure_kind_propagates_classified() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("[[fail:rate_limit]]");
    let err = engine
        .run(&Conversation::single_turn(skill, "go"))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::RateLimit));
}

#[test]
fn oneharness_server_overloaded_failure_kind_is_classified() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("[[fail:server_overloaded]]");
    let err = engine
        .run(&Conversation::single_turn(skill, "go"))
        .unwrap_err();

    assert_eq!(err.kind(), Some(ProviderErrorKind::Overloaded));
    assert!(err.to_string().contains("server_overloaded"), "{err}");
}

#[test]
fn oneharness_app_server_lost_failure_kind_is_classified() {
    // A report whose candidate itself carries oneharness 0.28's `app_server_lost`
    // — the shared Codex server went away under the turn — rather than a chain
    // that fell through on it. The candidate and the task are both fine, so it
    // is no environment category onejudge names; the token still reaches the
    // caller verbatim.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("[[fail:app_server_lost]]");
    let err = engine
        .run(&Conversation::single_turn(skill, "go"))
        .unwrap_err();

    assert_eq!(err.kind(), Some(ProviderErrorKind::Other));
    assert!(err.to_string().contains("app_server_lost"), "{err}");
}

#[test]
fn oneharness_judge_decides_over_the_transcript() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("[[reply:the change was committed and pushed]]");
    let outcome = engine
        .run(&Conversation::single_turn(skill, "commit"))
        .unwrap();
    let hit = engine
        .judge_boolean("committed", &outcome.transcript)
        .unwrap();
    assert_eq!(hit.value, JudgeValue::Bool(true));
    let miss = engine
        .judge_boolean("rolled back", &outcome.transcript)
        .unwrap();
    assert_eq!(miss.value, JudgeValue::Bool(false));
}

#[test]
fn oneharness_threads_one_session_name() {
    // The engine always threads `<base>-skill` across turns (the uniform --session
    // handle); the fake echoes the received name back.
    let capable = fake_oneharness();
    let engine = Engine::new(&capable, settings().with_session_name("run-9"));
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[echo-session]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "run-9-skill");
    let telemetry = outcome.telemetry.expect("oneharness telemetry");
    assert_eq!(telemetry.agent.model_ms, Some(10));
    assert_eq!(telemetry.agent.tool_ms, Some(3));
    assert_eq!(telemetry.agent.time_to_first_token_ms, Some(2));
    assert_eq!(
        telemetry.agent.usage.as_ref().unwrap().output_tokens,
        Some(1)
    );
    assert_eq!(telemetry.agent.session_ids, ["native-run-9-skill"]);
    assert!(telemetry.judge.session_ids.is_empty());
    assert_eq!(telemetry.sessions.len(), 1);
    assert_eq!(telemetry.sessions[0].role, onejudge::TelemetryRole::Agent);
    assert_eq!(telemetry.sessions[0].turn_index, 1);
    assert!(telemetry.sessions[0].history_id.is_some());
}

#[test]
fn oneharness_retries_without_session_when_unsupported() {
    // The fake rejects the first `--session` call with oneharness's "does not
    // support --session" text; onejudge must retry the call once without --session
    // (re-inlining the transcript), so the run still succeeds. On the retry no name
    // is threaded, so `[[echo-session]]` reports "no-session".
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("run-x"));
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reject-session]][[echo-session]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(outcome.transcript.messages[1].content, "no-session");
}

/// Each `--history-name` value the double's argv log recorded, one per spawned
/// invocation, paired with whether that invocation also carried `--session`.
fn recorded_history_names(log: &std::path::Path) -> Vec<(Option<String>, bool)> {
    std::fs::read_to_string(log)
        .unwrap()
        .split("=== argv ===\n")
        .filter(|argv| !argv.is_empty())
        .map(|argv| {
            let args: Vec<&str> = argv.lines().collect();
            let name = args
                .windows(2)
                .find(|w| w[0] == "--history-name")
                .map(|w| w[1].to_string());
            (name, args.contains(&"--session"))
        })
        .collect()
}

#[test]
fn judge_side_calls_record_under_names_derived_from_the_run_session() {
    // Every judge-side party spawns the real `oneharness` argv, recorded by the
    // double. The supervisor's harness cannot bind a session, so each of its
    // turns is refused once and retried without `--session` — and the retry must
    // still carry the name, or the turn is recorded under a prompt-derived one.
    let log = scratch_path("judge-side-history-names.argv");
    let _ = std::fs::remove_file(&log);
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("run-h"));
    let steer = format!("[[record-argv:{}]]", log.display());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:done]]"),
            "go",
            SimulatedUser::new(format!("A tester. [[reject-session]]{steer}"))
                .done_when("done")
                .max_turns(2),
        ))
        .unwrap();
    assert!(outcome.transcript.assistant_turns() >= 1);
    let supervisor = recorded_history_names(&log);
    assert!(!supervisor.is_empty(), "the supervisor ran");
    assert!(
        supervisor
            .iter()
            .all(|call| call == &(Some("run-h-user".to_string()), false)),
        "every supervisor turn is the sessionless retry, named after the run: {supervisor:?}"
    );

    std::fs::remove_file(&log).unwrap();
    engine
        .judge_boolean(&format!("said done {steer}"), &outcome.transcript)
        .unwrap();
    engine
        .judge_numeric(
            &format!("said done {steer}"),
            0.0,
            10.0,
            &outcome.transcript,
        )
        .unwrap();
    engine
        .assess(&format!("anything left? {steer}"), &outcome.transcript)
        .unwrap();
    assert_eq!(
        recorded_history_names(&log),
        [
            (Some("run-h-judge".to_string()), false),
            (Some("run-h-judge".to_string()), false),
            (Some("run-h-assess".to_string()), false),
        ]
    );

    // A library caller invoking the provider directly, with no engine to name a
    // base session, gets oneharness's own derived name — no `--history-name`.
    std::fs::remove_file(&log).unwrap();
    let unscoped = fake_oneharness();
    unscoped
        .judge(
            &onejudge::JudgeQuery {
                kind: onejudge::JudgeKind::Boolean,
                criterion: &format!("said done {steer}"),
                scale: None,
            },
            &outcome.transcript.messages,
        )
        .unwrap();
    assert_eq!(recorded_history_names(&log), [(None, false)]);
    let _ = std::fs::remove_file(&log);
}

// The streamed provider protocol these journeys hold to is docs/streaming.md.

/// A streamed [`OneharnessProvider`]: the same double, driven with `--stream`, so
/// its stdout is the NDJSON protocol rather than one buffered report document.
fn streaming_oneharness() -> OneharnessProvider {
    fake_oneharness().with_streaming(true)
}

#[test]
fn streamed_events_reach_the_sink_before_the_turn_ends() {
    // The double publishes its event line, then blocks until the file this sink
    // creates exists — so the run can only finish if the event really arrived
    // *during* the turn. A build that buffered events instead would never release
    // the double, which fails loudly on its own timeout rather than hanging.
    let release = scratch_path("streamed-release.marker");
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with(&format!(
        "[[reply:streamed reply]][[event:git commit -m fix]][[stream-wait:{}]]",
        release.display()
    ));
    let mut seen = Vec::new();
    let outcome = engine
        .run_streaming(
            &Conversation::single_turn(skill, "commit it"),
            &mut |event| {
                seen.push(event.event.summary());
                std::fs::write(&release, b"go").unwrap();
                ControlFlow::Continue(())
            },
        )
        .unwrap();

    assert_eq!(seen.len(), 1, "the event was delivered live");
    assert!(seen[0].contains("git commit -m fix"));
    // The terminal `result` line's report is parsed exactly as a bare one is: the
    // turn carries the same reply, events, and prompt-cache usage.
    assert_eq!(outcome.transcript.messages[1].content, "streamed reply");
    assert_eq!(
        outcome
            .transcript
            .count_tool_events(&ToolQuery::tool("bash")),
        1
    );
    assert_eq!(outcome.usage.unwrap().cache_read_tokens, Some(7));
    assert!(!outcome.stopped_early);
    let _ = std::fs::remove_file(&release);
}

#[test]
fn a_streamed_provider_still_threads_the_session_and_multi_turn_loop() {
    // Streaming does not change the loop's own contract: the caller-owned session
    // name is threaded across turns, and the buffered judge side still drives the
    // simulated user.
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("streamed"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[echo-session]]"),
            "start",
            SimulatedUser::new("A patient tester.").max_turns(2),
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 2);
    assert_eq!(outcome.transcript.messages[1].content, "streamed-skill");
}

#[test]
fn a_declared_streaming_provider_that_degrades_to_a_bare_report_still_runs() {
    // The one deliberate tolerance: a provider that declared streaming but wrote
    // the single document a non-streaming run writes is not a failure.
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:degraded but fine]][[stream-bare]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "degraded but fine");
}

#[test]
fn a_codex_reindex_line_is_passed_over_and_the_turn_still_streams() {
    let provider = streaming_oneharness();
    let mut seen = Vec::new();
    let outcome = Engine::new(&provider, settings())
        .run_streaming(
            &Conversation::single_turn(
                skill_with("[[reply:indexed]][[event:ls]][[stream-reindex]]"),
                "go",
            ),
            &mut |event| {
                seen.push(event.event.kind.clone());
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    assert_eq!(seen, ["tool_call"]);
    assert_eq!(outcome.transcript.messages[1].content, "indexed");
}

#[test]
fn a_malformed_stream_fails_loudly_with_a_named_protocol_error() {
    for (marker, needle) in [
        ("[[stream-garbage]]", "was not valid JSON"),
        ("[[stream-unknown]]", "unknown run stream envelope type"),
        ("[[stream-truncate]]", "ended without a terminal"),
    ] {
        let provider = streaming_oneharness();
        let engine = Engine::new(&provider, settings());
        let err = engine
            .run(&Conversation::single_turn(
                skill_with(&format!("[[reply:ok]][[event:ls]]{marker}")),
                "go",
            ))
            .unwrap_err();
        assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol), "{marker}");
        assert!(err.to_string().contains(needle), "{marker}: {err}");
    }
}

#[test]
fn content_after_the_terminal_result_fails_across_the_real_boundary() {
    // The grammar is `event* result EOF`. A real subprocess that keeps writing
    // after its terminal line is rejected whatever it writes — the report is not
    // banked and the trailing line is not swallowed.
    for kind in ["unknown", "event", "result"] {
        let provider = streaming_oneharness();
        let engine = Engine::new(&provider, settings());
        let err = engine
            .run(&Conversation::single_turn(
                skill_with(&format!("[[reply:ok]][[stream-trailing:{kind}]]")),
                "go",
            ))
            .unwrap_err();
        assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol), "{kind}");
        assert!(
            err.to_string()
                .contains("wrote a line after its terminal `result` line"),
            "{kind}: {err}"
        );
    }
}

#[test]
fn a_complete_stream_from_a_process_that_then_died_is_still_a_failure() {
    // The report arrived, but the harness process did not survive writing it. The
    // run fails on the exit status rather than quietly banking a turn from a
    // process that crashed.
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:ok]][[stream-then-fail]]"),
            "go",
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
    assert!(err.to_string().contains("oneharness exited with"), "{err}");
}

#[test]
fn a_buffered_provider_replays_events_and_honors_a_breaking_sink() {
    // Not every provider streams. A buffered one still satisfies the streaming
    // contract by replaying the finished turn's events, and a sink that breaks on
    // the first stops the replay and the run.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with("[[reply:done]][[event:git status]]");
    let mut seen = 0;
    let started = std::time::Instant::now();
    let outcome = engine
        .run_streaming(
            &Conversation::multi_turn(skill, "go", SimulatedUser::new("A tester.").max_turns(5)),
            &mut |_event| {
                seen += 1;
                ControlFlow::Break(())
            },
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(seen, 1);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the child was waited out, not torn down: {elapsed:?}"
    );
    assert!(outcome.stopped_early);
    assert_eq!(outcome.transcript.assistant_turns(), 1);
}

#[test]
fn a_streamed_run_still_recovers_from_a_rejected_session() {
    // The child exits before writing a terminal line, so the stream violation is
    // what onejudge sees first — but the child's stderr rides along on that error,
    // which is how the graceful `--session` retry still recognizes the failure.
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("streamed-x"));
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reject-session]][[echo-session]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "no-session");
}

#[test]
fn a_breaking_sink_tears_down_a_streamed_turn() {
    // Cancellation, across the real process boundary: the sink stops on the first
    // event and the provider tears the child down mid-turn. The double is blocked
    // before its terminal line on a file that never appears and gives up on its own
    // only after 30s, so the elapsed bound below is what proves the child was
    // *terminated* rather than waited out — and the run still reports the events it
    // did see, stopped early.
    //
    // The bound proves termination, not just an early return: the turn cannot come
    // back until the stderr drain reaches EOF, and EOF on that pipe requires every
    // process holding its write end to be gone. A build that abandoned the child
    // instead of killing it would sit here for the double's full 30s.
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings());
    let never = scratch_path("streamed-never.marker");
    let skill = skill_with(&format!(
        "[[reply:unreachable]][[event:git status]][[stream-wait:{}]]",
        never.display()
    ));
    let mut seen = 0;
    let started = std::time::Instant::now();
    let outcome = engine
        .run_streaming(
            &Conversation::multi_turn(skill, "go", SimulatedUser::new("A tester.").max_turns(5)),
            &mut |_event| {
                seen += 1;
                ControlFlow::Break(())
            },
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(seen, 1);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "the child was waited out, not torn down: {elapsed:?}"
    );
    assert!(outcome.stopped_early);
    assert_eq!(
        outcome
            .transcript
            .count_tool_events(&ToolQuery::tool("bash")),
        1,
        "the delivered event is kept on the abandoned turn"
    );
}

#[test]
fn cancelling_a_streamed_turn_terminates_the_harness_oneharness_spawned() {
    // The descendant that matters is the harness, and onejudge can never signal it:
    // oneharness makes every harness its own process-group leader. So cancellation
    // has to be cooperative — close oneharness's stdout and let *it* terminate the
    // tree it owns. The double models both halves: it spawns a detached stand-in,
    // publishes its pid and a liveness port, and tears it down only when its own
    // stdout breaks. A build that killed oneharness outright never delivers that
    // signal, and the stand-in below outlives the turn.
    let handle = scratch_path("streamed-descendant.handle");
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with(&format!(
        "[[reply:unreachable]][[stream-descendant:{}]]",
        handle.display()
    ));
    let mut live = None;
    let outcome = engine
        .run_streaming(&Conversation::single_turn(skill, "go"), &mut |_event| {
            // Recorded mid-turn, and asserted live here, so the check after the
            // run cannot pass against a stand-in that never started.
            let (pid, port) = descendant_handle(&handle);
            assert!(
                descendant_is_running(port),
                "the harness stand-in (pid {pid}) was not running during the turn"
            );
            live = Some((pid, port));
            ControlFlow::Break(())
        })
        .unwrap();
    assert!(outcome.stopped_early);

    let (pid, port) = live.expect("the sink saw an event");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while descendant_is_running(port) {
        assert!(
            std::time::Instant::now() < deadline,
            "the harness stand-in (pid {pid}) outlived the cancelled turn: onejudge \
             killed oneharness instead of closing the stream first, so oneharness \
             never terminated the process tree it owns"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // A stand-in that outlives its turn also outlives the test, and can be writing
    // its `.profraw` while `cargo llvm-cov` merges. It must not write into that set.
    assert_profile_is_detached(&handle);
    let _ = std::fs::remove_file(&handle);
}

#[cfg(unix)]
#[test]
fn cancelling_a_turn_terminates_a_harness_that_produces_no_output() {
    // The case a broken pipe cannot reach, and the one that used to orphan a live
    // harness. oneharness observes a closed stdout only on its *next* write, so a
    // harness that has gone silent never produces one: the run sat there, outlived
    // the teardown grace, and took the backstop SIGKILL — which, being uncatchable,
    // denied it the teardown of the tree it owns. The harness kept running and kept
    // billing after every cancel.
    //
    // What makes it terminable is signalling oneharness instead: since v0.6.9 its
    // `run` verb answers SIGTERM by cancelling, which its runner polls for on its
    // own slice — independent of whether the harness ever writes — and then reaps
    // the tree. The double models exactly that and nothing more: it emits one event
    // to cancel on, then never touches stdout again, and tears its stand-in down
    // only on SIGTERM.
    let handle = scratch_path("streamed-silent-descendant.handle");
    let provider = streaming_oneharness();
    let engine = Engine::new(&provider, settings());
    let skill = skill_with(&format!(
        "[[reply:unreachable]][[stream-silent-descendant:{}]]",
        handle.display()
    ));
    let mut live = None;
    let outcome = engine
        .run_streaming(&Conversation::single_turn(skill, "go"), &mut |_event| {
            // Asserted live mid-turn, so the check below cannot pass against a
            // stand-in that never started.
            let (pid, port) = descendant_handle(&handle);
            assert!(
                descendant_is_running(port),
                "the harness stand-in (pid {pid}) was not running during the turn"
            );
            live = Some((pid, port));
            ControlFlow::Break(())
        })
        .unwrap();
    assert!(outcome.stopped_early);

    let (pid, port) = live.expect("the sink saw an event");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while descendant_is_running(port) {
        assert!(
            std::time::Instant::now() < deadline,
            "the harness stand-in (pid {pid}) outlived the cancelled turn: a silent \
             harness never observes a closed pipe, so onejudge must signal oneharness \
             to make it tear down the process tree it owns"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_profile_is_detached(&handle);
    let _ = std::fs::remove_file(&handle);
}

#[test]
fn split_runs_the_skill_on_one_backend_and_judges_on_another() {
    // The skill runs on the fake oneharness; the judge and simulated user run on
    // the echo CommandProvider. Both are real subprocesses, composed by
    // SplitProvider, so a run exercises the split dispatch end to end.
    let split = SplitProvider::new(fake_oneharness(), echo());
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:hello there]]"),
            "go",
        ))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "hello there");

    // The judge side routes to the echo provider, which decides by substring.
    let hit = engine.judge_boolean("hello", &outcome.transcript).unwrap();
    assert_eq!(hit.value, JudgeValue::Bool(true));
    let miss = engine
        .judge_boolean("goodbye forever", &outcome.transcript)
        .unwrap();
    assert_eq!(miss.value, JudgeValue::Bool(false));
}

#[test]
fn split_drives_a_multi_turn_conversation_across_both_backends() {
    let split = SplitProvider::new(fake_oneharness(), echo());
    let engine = Engine::new(&split, settings().with_session_name("split-run"));
    let user = SimulatedUser::new("A patient tester.").max_turns(2);
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:working]]"),
            "start",
            user,
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 2);
    assert!(outcome
        .transcript
        .messages
        .iter()
        .any(|m| m.content.contains("what about the next step")));
}

// The judge side as a LIST: a `JudgePanel` of echo doubles composed as the judge
// half of a `SplitProvider`, each judge steered through its own argv (the
// persona, task and transcript are the same for every judge, by contract).

/// The echo double with extra argv markers (see its module docs).
fn echo_with(markers: &[&str]) -> CommandProvider {
    let mut argv = vec![doubles::echo_provider().to_string()];
    argv.extend(markers.iter().map(|m| (*m).to_string()));
    CommandProvider::new(argv).unwrap()
}

/// A panel of labelled echo judges, every one of kind `command`.
fn panel(judges: Vec<(&str, CommandProvider)>) -> JudgePanel<CommandProvider> {
    JudgePanel::new(
        judges
            .into_iter()
            .map(|(label, judge)| JudgeEntry::new(label, "command", judge))
            .collect(),
    )
    .unwrap()
}

fn decision(judge: &str, decision: Decision, reason: &str) -> JudgeDecision {
    JudgeDecision {
        judge: judge.into(),
        kind: "command".into(),
        decision,
        reason: reason.into(),
        labels: Default::default(),
        run_id: None,
        posture: None,
        events: Vec::new(),
    }
}

/// Every `session` the supervisor requests logged at `path` carried.
fn recorded_sessions(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("the judge recorded its requests")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|request| request["op"] == "supervisor")
        .map(|request| request["session"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_panel_whose_judges_all_complete_completes_the_run_with_each_reason_attributed() {
    let reviewer_log = scratch_path("panel-all-done-reviewer.jsonl");
    let lint_log = scratch_path("panel-all-done-lint.jsonl");
    let split = SplitProvider::new(
        echo(),
        panel(vec![
            (
                "reviewer",
                echo_with(&[
                    "[[supervisor-complete:tests pass]]",
                    &format!("[[record:{}]]", reviewer_log.display()),
                ]),
            ),
            (
                "lint",
                echo_with(&[
                    "[[supervisor-complete:lint clean]]",
                    &format!("[[record:{}]]", lint_log.display()),
                ]),
            ),
        ]),
    );
    let engine = Engine::new(&split, settings().with_session_name("panel-run"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap();

    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(
        outcome.completion_reason.as_deref(),
        Some("[reviewer] tests pass; [lint] lint clean")
    );
    assert_eq!(
        outcome.judge_decisions,
        vec![JudgedTurn {
            turn: 1,
            decisions: vec![
                decision("reviewer", Decision::Done, "tests pass"),
                decision("lint", Decision::Done, "lint clean"),
            ],
        }]
    );
    assert_eq!(
        recorded_sessions(&reviewer_log),
        ["panel-run-user-reviewer"]
    );
    assert_eq!(recorded_sessions(&lint_log), ["panel-run-user-lint"]);
    let labels: Vec<(onejudge::TelemetryRole, &str, Option<&str>)> = outcome
        .processes
        .iter()
        .map(|p| (p.role, p.op.as_str(), p.judge.as_deref()))
        .collect();
    assert_eq!(
        labels,
        [
            (onejudge::TelemetryRole::Agent, "respond", None),
            (
                onejudge::TelemetryRole::Judge,
                "supervisor",
                Some("reviewer")
            ),
            (onejudge::TelemetryRole::Judge, "supervisor", Some("lint")),
        ]
    );
    // Usage is summed across the judges (each supervisor answer costs 1/1).
    let usage = outcome.usage.unwrap();
    assert_eq!(usage.output_tokens, Some(1 + 2));
}

#[test]
fn one_continuing_judge_hands_the_worker_its_block_under_the_judges_header() {
    let split = SplitProvider::new(
        echo(),
        panel(vec![
            (
                "reviewer",
                echo_with(&["[[supervisor-complete:looks right]]"]),
            ),
            (
                "lint",
                echo_with(&["[[supervisor-continue:Fix the two lint findings.]]"]),
            ),
        ]),
    );
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(2),
        ))
        .unwrap();

    // The worker's next user turn is exactly the continuing judge's message under
    // its header — the judge that completed contributes nothing to it.
    let expected = "## Judge `lint` (command)\n\nFix the two lint findings.";
    assert_eq!(outcome.transcript.messages[2].role, Role::User);
    assert_eq!(outcome.transcript.messages[2].content, expected);
    assert_eq!(
        outcome.transcript.messages[3].content,
        format!("echo: {expected}")
    );
    assert_eq!(
        outcome.judge_decisions,
        vec![JudgedTurn {
            turn: 1,
            decisions: vec![
                decision("reviewer", Decision::Done, "looks right"),
                decision(
                    "lint",
                    Decision::Continue,
                    "continue: Fix the two lint findings."
                ),
            ],
        }]
    );
}

#[test]
fn several_continuing_judges_stack_their_blocks_in_list_order() {
    let split = SplitProvider::new(
        echo(),
        panel(vec![
            (
                "reviewer",
                echo_with(&["[[supervisor-continue:Add the missing test.]]"]),
            ),
            (
                "lint",
                echo_with(&["[[supervisor-continue:Fix the lint.]]"]),
            ),
        ]),
    );
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(2),
        ))
        .unwrap();
    assert_eq!(
        outcome.transcript.messages[2].content,
        "## Judge `reviewer` (command)\n\nAdd the missing test.\n\n\
         ## Judge `lint` (command)\n\nFix the lint."
    );
    assert_eq!(outcome.judge_decisions.len(), 1);
    assert_eq!(
        outcome.judge_decisions[0]
            .decisions
            .iter()
            .map(|d| d.decision)
            .collect::<Vec<_>>(),
        [Decision::Continue, Decision::Continue]
    );
}

#[test]
fn a_judge_that_fails_while_another_is_still_running_fails_the_run_after_both_returned() {
    // `reviewer` exits non-zero at once; `lint` is still deciding for 800 ms. The
    // panel waits for `lint`, then fails the run with the error naming `reviewer`
    // — classified as that judge's own failure — and both decisions are on the
    // record for the turn that failed.
    let stamp = scratch_path("panel-one-fails.stamp");
    let split = SplitProvider::new(
        echo(),
        panel(vec![
            ("reviewer", echo_with(&["[[supervisor-exit]]"])),
            (
                "lint",
                echo_with(&[
                    "[[supervisor-sleep:800]]",
                    "[[supervisor-continue:Fix the lint.]]",
                    &format!("[[supervisor-stamp:{}]]", stamp.display()),
                ]),
            ),
        ]),
    );
    let engine = Engine::new(&split, settings());
    let started = std::time::Instant::now();
    let error = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();

    assert!(
        started.elapsed() >= std::time::Duration::from_millis(800),
        "the panel returned before the slow judge did"
    );
    assert!(stamp.exists(), "the slow judge finished its decision");
    let onejudge::Error::Provider {
        context,
        message,
        kind,
    } = &error
    else {
        panic!("a classified provider error: {error}")
    };
    assert_eq!(context, "supervise[reviewer]");
    assert_eq!(*kind, Some(ProviderErrorKind::Protocol));
    assert!(
        message.starts_with("[reviewer] failed: provider error (supervisor): provider exited with"),
        "{message}"
    );
    assert!(
        message.ends_with("; [lint] continue: continue: Fix the lint."),
        "{message}"
    );
    // The turn that failed is on the engine's record — a failed run still reports
    // what every judge said, the one that failed included, so it can never be
    // read as a pass.
    let recorded = engine.judge_decisions();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].turn, 1);
    assert_eq!(recorded[0].decisions[0].judge, "reviewer");
    assert_eq!(recorded[0].decisions[0].decision, Decision::Error);
    assert!(
        recorded[0].decisions[0]
            .reason
            .starts_with("provider error (supervisor): provider exited with"),
        "{:?}",
        recorded[0].decisions[0]
    );
    assert_eq!(
        recorded[0].decisions[1],
        decision("lint", Decision::Continue, "continue: Fix the lint.")
    );
}

#[test]
fn two_judges_run_at_the_same_time_not_one_after_the_other() {
    // Each judge sleeps 1500 ms before deciding. Run one after the other the
    // supervisor turn costs 3000 ms; run concurrently it costs the slowest judge.
    // The wall-clock bound is the contract; the stamped intervals are the
    // mechanism, proven to overlap rather than merely to have been fast.
    const SLEEP_MS: u64 = 1500;
    let a = scratch_path("panel-overlap-a.stamp");
    let b = scratch_path("panel-overlap-b.stamp");
    let sleeper = |stamp: &std::path::Path| {
        echo_with(&[
            &format!("[[supervisor-sleep:{SLEEP_MS}]]"),
            "[[supervisor-complete:slept]]",
            &format!("[[supervisor-stamp:{}]]", stamp.display()),
        ])
    };
    let split = SplitProvider::new(echo(), panel(vec![("a", sleeper(&a)), ("b", sleeper(&b))]));
    let engine = Engine::new(&split, settings());
    let started = std::time::Instant::now();
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(2),
        ))
        .unwrap();
    let wall = started.elapsed();
    assert_eq!(
        outcome.completion_reason.as_deref(),
        Some("[a] slept; [b] slept")
    );
    assert!(
        wall >= std::time::Duration::from_millis(SLEEP_MS),
        "the judges really slept: {wall:?}"
    );
    assert!(
        wall < std::time::Duration::from_millis(2 * SLEEP_MS),
        "the run took {wall:?}, at least the sum of the two sleeps — the judges ran in sequence"
    );
    let interval = |stamp: &std::path::Path| -> (u128, u128) {
        let text = std::fs::read_to_string(stamp).expect("the judge stamped its decision");
        let (start, end) = text.trim().split_once(' ').unwrap();
        (start.parse().unwrap(), end.parse().unwrap())
    };
    let (a_start, a_end) = interval(&a);
    let (b_start, b_end) = interval(&b);
    assert!(
        a_start < b_end && b_start < a_end,
        "the two decisions did not overlap: a={a_start}..{a_end} b={b_start}..{b_end}"
    );
}

#[test]
fn a_panel_of_one_hands_the_bare_session_through_and_attributes_nothing() {
    // The single-judge shape every existing config has, through the panel path:
    // no header, no prefix, the bare `<base>-user` session, and no label on the
    // judge's process records — but its decision is still recorded, because a
    // panel of one is still a panel.
    let log = scratch_path("panel-of-one.jsonl");
    let split = SplitProvider::new(
        echo(),
        panel(vec![(
            "only",
            echo_with(&[&format!("[[record:{}]]", log.display())]),
        )]),
    );
    let engine = Engine::new(&split, settings().with_session_name("one"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.")
                .done_when("next step")
                .max_turns(4),
        ))
        .unwrap();
    assert_eq!(
        outcome.transcript.messages[2].content,
        "Thanks — and what about the next step?"
    );
    assert_eq!(
        outcome.completion_reason.as_deref(),
        Some("completion criterion found in transcript")
    );
    assert_eq!(recorded_sessions(&log), ["one-user", "one-user"]);
    assert!(outcome.processes.iter().all(|p| p.judge.is_none()));
    assert_eq!(
        outcome.judge_decisions,
        vec![
            JudgedTurn {
                turn: 1,
                decisions: vec![decision(
                    "only",
                    Decision::Continue,
                    "completion criterion not yet met"
                )],
            },
            JudgedTurn {
                turn: 2,
                decisions: vec![decision(
                    "only",
                    Decision::Done,
                    "completion criterion found in transcript"
                )],
            },
        ]
    );
}

#[test]
fn a_panel_of_oneharness_judges_labels_each_judges_attribution_and_session_link() {
    // The label on `telemetry.attribution[]` / `sessions[]` is stamped by the panel
    // onto records only an oneharness-backed judge produces, so the judges here
    // are the fake oneharness double rather than the echo one — and each judge's
    // native session is linked under its own label.
    let split = SplitProvider::new(
        fake_oneharness(),
        JudgePanel::new(vec![
            JudgeEntry::new("reviewer", "oneharness", fake_oneharness()),
            JudgeEntry::new("second", "oneharness", fake_oneharness()),
        ])
        .unwrap(),
    );
    let engine = Engine::new(&split, settings().with_session_name("labelled"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("[[reply:ok]]"),
            "start",
            SimulatedUser::new("A patient tester.").max_turns(2),
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 2);
    let telemetry = outcome.telemetry.expect("telemetry");
    let judged: Vec<(onejudge::TelemetryRole, Option<&str>)> = telemetry
        .attribution
        .iter()
        .map(|a| (a.role, a.judge.as_deref()))
        .collect();
    assert_eq!(
        judged,
        [
            (onejudge::TelemetryRole::Agent, None),
            (onejudge::TelemetryRole::Agent, None),
            (onejudge::TelemetryRole::Judge, Some("reviewer")),
            (onejudge::TelemetryRole::Judge, Some("second")),
        ],
        "{:#?}",
        telemetry.attribution
    );
    let linked: Vec<(onejudge::TelemetryRole, Option<&str>)> = telemetry
        .sessions
        .iter()
        .map(|s| (s.role, s.judge.as_deref()))
        .collect();
    assert_eq!(
        linked,
        [
            (onejudge::TelemetryRole::Agent, None),
            (onejudge::TelemetryRole::Agent, None),
            (onejudge::TelemetryRole::Judge, Some("reviewer")),
            (onejudge::TelemetryRole::Judge, Some("second")),
        ],
        "{:#?}",
        telemetry.sessions
    );
    assert!(outcome
        .processes
        .iter()
        .filter(|p| p.role == onejudge::TelemetryRole::Judge)
        .all(|p| matches!(p.judge.as_deref(), Some("reviewer" | "second"))));
}

#[test]
fn a_panel_conjoins_boolean_verdicts_and_stacks_assessments_under_headers() {
    let split = SplitProvider::new(echo(), panel(vec![("a", echo()), ("b", echo())]));
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("Be helpful."), "hi"))
        .unwrap();
    // Both echo judges decide by substring, so the conjunction agrees with each.
    let hit = engine.judge_boolean("echo", &outcome.transcript).unwrap();
    assert_eq!(hit.value, JudgeValue::Bool(true));
    assert_eq!(
        hit.reason,
        "[a] criterion found in transcript; [b] criterion found in transcript"
    );
    let miss = engine.judge_boolean("nope", &outcome.transcript).unwrap();
    assert_eq!(miss.value, JudgeValue::Bool(false));
    let score = engine
        .judge_numeric("echo", 1.0, 5.0, &outcome.transcript)
        .unwrap();
    assert_eq!(score.value, JudgeValue::Number(5.0));
    let assessment = engine.assess("follow-ups", &outcome.transcript).unwrap();
    assert_eq!(
        assessment.text,
        "## Judge `a` (command)\n\nAssessment for `follow-ups`.\n\n\
         ## Judge `b` (command)\n\nAssessment for `follow-ups`."
    );
}

// `LlmlintProvider` meets llmlint at the process boundary only, so the double
// here is a stand-in for the `llmlint` CLI itself (`onejudge-fake-llmlint`),
// scripted through the environment this test process hands it: the exit code
// per run, what it writes, and where to record the argv it was given. The only
// thing faked is llmlint's own verdict.

fn fake_llmlint_bin() -> &'static str {
    doubles::fake_llmlint()
}

/// Script the double for this test process: `exits` is its per-run outcome list
/// (`docs` on the double), and the returned path is where it records its argv.
fn script_llmlint(name: &str, exits: &str) -> std::path::PathBuf {
    let argv = scratch_path(&format!("llmlint-{name}.argv.jsonl"));
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_ARGV", &argv);
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_EXIT", exits);
    std::env::remove_var("ONEJUDGE_FAKE_LLMLINT_STDOUT");
    std::env::remove_var("ONEJUDGE_FAKE_LLMLINT_STDERR");
    std::env::remove_var("ONEJUDGE_FAKE_LLMLINT_POINTER");
    std::env::remove_var("ONEJUDGE_FAKE_LLMLINT_VERSION");
    argv
}

/// An [`LlmlintProvider`] over the double, probed on construction like any other.
fn fake_llmlint() -> LlmlintProvider {
    LlmlintProvider::new(fake_llmlint_bin()).unwrap()
}

/// The argv lines the double recorded at `path`, in the order they arrived.
fn recorded_argv(path: &std::path::Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(path)
        .expect("the double recorded its argv")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The `--label`s the contract spells for a run of the judge `judge` deciding on
/// turn `turn` of a run whose base session is `onejudge` (the default).
fn labels_argv(judge: &str, turn: usize) -> Vec<String> {
    [
        "--label".to_string(),
        "session=onejudge".to_string(),
        "--label".to_string(),
        format!("judge={judge}"),
        "--label".to_string(),
        format!("turn={turn}"),
    ]
    .into()
}

/// [`labels_argv`] as the map a decision records.
fn labels_map(judge: &str, turn: usize) -> std::collections::BTreeMap<String, String> {
    [
        ("session", "onejudge".to_string()),
        ("judge", judge.to_string()),
        ("turn", turn.to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect()
}

/// The argv the contract spells for one `lint` run over `worktree` by the judge
/// `judge` on turn `turn`, with no `-c` / `--diff` / extra arguments.
fn lint_argv(worktree: &str, judge: &str, turn: usize) -> Vec<String> {
    let mut argv = lint_base_argv(worktree);
    argv.extend(labels_argv(judge, turn));
    argv
}

/// The fixed head of every `lint` run's argv, before any `-c` / `--diff` /
/// labels / extra arguments.
fn lint_base_argv(worktree: &str) -> Vec<String> {
    [
        "lint",
        "--cwd",
        worktree,
        "--format",
        "human",
        "--color",
        "never",
        "--progress",
        "never",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// The report the double writes for a failing run (its module doc), as the
/// provider hands it on: trailing whitespace trimmed, nothing else touched.
const FAILING_REPORT: &str = "\
FAIL  scripts_are_quiet_on_success
  scripts/release-probe.sh:12: prints a banner on every successful run
  rationale: a script that succeeds should print one line or nothing
1 failed, 3 passed, 0 skipped, 0 not relevant";

const FAILING_SUMMARY: &str = "1 failed, 3 passed, 0 skipped, 0 not relevant";
const CLEAN_SUMMARY: &str = "0 failed, 4 passed, 0 skipped, 0 not relevant";

#[test]
fn an_llmlint_judge_with_failing_rules_hands_the_worker_its_report_verbatim() {
    // Two llmlint judges on one worker — one bare, one carrying a config, a
    // comparison base and extra arguments — both of whose runs fail. The worker's
    // next user turn is each judge's report verbatim under its header, and the
    // argv each run was given is exactly what the contract spells.
    let argv = script_llmlint("failing", "1");
    let split = SplitProvider::new(
        echo(),
        JudgePanel::new(vec![
            JudgeEntry::new("lint", "llmlint", fake_llmlint()),
            JudgeEntry::new(
                "strict",
                "llmlint",
                fake_llmlint()
                    .with_config("llmlint.strict.yml")
                    .with_diff_base("origin/main")
                    .with_args(["--rule", "scripts_are_quiet_on_success"]),
            ),
        ])
        .unwrap(),
    );
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(2),
        ))
        .unwrap();

    let expected = format!(
        "## Judge `lint` (llmlint)\n\n{FAILING_REPORT}\n\n\
         ## Judge `strict` (llmlint)\n\n{FAILING_REPORT}"
    );
    assert_eq!(outcome.transcript.messages[2].role, Role::User);
    assert_eq!(outcome.transcript.messages[2].content, expected);
    assert_eq!(
        outcome.transcript.messages[3].content,
        format!("echo: {expected}")
    );
    let kinds_and_decisions: Vec<(&str, &str, Decision, &str)> = outcome.judge_decisions[0]
        .decisions
        .iter()
        .map(|d| {
            (
                d.judge.as_str(),
                d.kind.as_str(),
                d.decision,
                d.reason.as_str(),
            )
        })
        .collect();
    assert_eq!(
        kinds_and_decisions,
        [
            ("lint", "llmlint", Decision::Continue, FAILING_SUMMARY),
            ("strict", "llmlint", Decision::Continue, FAILING_SUMMARY),
        ]
    );
    // Each decision links to its own llmlint run: the labels it was passed and
    // the history id parsed from the pointer that run wrote on stderr.
    type Link<'a> = (
        &'a str,
        &'a std::collections::BTreeMap<String, String>,
        Option<&'a str>,
    );
    let links: Vec<Link<'_>> = outcome.judge_decisions[0]
        .decisions
        .iter()
        .map(|d| (d.judge.as_str(), &d.labels, d.run_id.as_deref()))
        .collect();
    assert_eq!(
        links,
        [
            ("lint", &labels_map("lint", 1), Some("fake-lint-1")),
            ("strict", &labels_map("strict", 1), Some("fake-strict-1")),
        ]
    );

    // The argv: one `--version` probe per provider built, then one `lint` run per
    // judge for the one supervisor decision. The two judges run at the same time,
    // so their lines land in either order.
    let mut recorded = recorded_argv(&argv);
    recorded.sort();
    // Each judge's labels name it by its panel label — the `judge` field of its
    // decision — and sit after `-c` / `--diff` and before the caller's `args`.
    let mut strict = lint_base_argv("/skills/demo");
    strict.extend(
        [
            "-c",
            "llmlint.strict.yml",
            "--diff",
            "--diff-base",
            "origin/main",
        ]
        .map(str::to_string),
    );
    strict.extend(labels_argv("strict", 1));
    strict.extend(["--rule", "scripts_are_quiet_on_success"].map(str::to_string));
    let mut expected_argv = vec![
        vec!["--version".to_string()],
        vec!["--version".to_string()],
        lint_argv("/skills/demo", "lint", 1),
        strict,
    ];
    expected_argv.sort();
    assert_eq!(recorded, expected_argv);

    let judge_processes: Vec<(&str, &str, Option<&str>)> = outcome
        .processes
        .iter()
        .filter(|p| p.role == onejudge::TelemetryRole::Judge)
        .map(|p| (p.op.as_str(), p.program.as_str(), p.judge.as_deref()))
        .collect();
    assert_eq!(
        judge_processes,
        [
            ("supervise", fake_llmlint_bin(), Some("lint")),
            ("supervise", fake_llmlint_bin(), Some("strict")),
        ]
    );
    let telemetry = outcome.telemetry.expect("telemetry");
    assert!(telemetry.judge.tool_ms.is_some(), "{telemetry:#?}");
    assert!(telemetry
        .attribution
        .iter()
        .all(|a| a.role == onejudge::TelemetryRole::Agent));
}

#[test]
fn an_llmlint_judge_whose_rules_all_hold_completes_the_run_with_the_summary_line() {
    let argv = script_llmlint("clean", "0");
    let split = SplitProvider::new(echo(), fake_llmlint());
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 1);
    assert_eq!(outcome.completion_reason.as_deref(), Some(CLEAN_SUMMARY));
    // The boolean re-judge over the finished transcript is the same run again,
    // and answers `true` with the same reason.
    let verdict = engine
        .judge_boolean("the tree is lint-clean", &outcome.transcript)
        .unwrap();
    assert_eq!(verdict.value, JudgeValue::Bool(true));
    assert_eq!(verdict.reason, CLEAN_SUMMARY);
    assert_eq!(
        recorded_argv(&argv),
        // Outside a panel the judge label is `llmlint`; the re-judge decides on
        // the same (only) assistant turn as the supervisor did.
        [
            vec!["--version".to_string()],
            lint_argv("/skills/demo", "llmlint", 1),
            lint_argv("/skills/demo", "llmlint", 1),
        ]
    );
    let ops: Vec<String> = engine
        .spawned_processes()
        .into_iter()
        .map(|p| p.op)
        .collect();
    assert_eq!(ops, ["respond", "supervise", "judge"]);
}

#[test]
fn an_llmlint_run_that_could_not_complete_fails_the_turn_and_is_never_a_verdict() {
    script_llmlint("incomplete", "2");
    let split = SplitProvider::new(echo(), fake_llmlint());
    let engine = Engine::new(&split, settings());
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Other), "{err}");
    let onejudge::Error::Provider {
        context, message, ..
    } = &err
    else {
        panic!("a provider error: {err}");
    };
    assert_eq!(context, "supervise");
    assert!(
        message
            .starts_with("llmlint could not complete (exit 2): error: could not resolve harness"),
        "{message}"
    );
    // The failed run still records the judge-side process and its wall time.
    assert_eq!(
        engine
            .spawned_processes()
            .into_iter()
            .map(|p| p.op)
            .collect::<Vec<_>>(),
        ["respond", "supervise"]
    );
    assert!(engine
        .telemetry()
        .expect("telemetry")
        .judge
        .tool_ms
        .is_some());
}

#[test]
fn an_llmlint_run_that_exits_with_any_other_code_is_the_same_classified_error() {
    script_llmlint("exit-7", "7");
    let provider = fake_llmlint();
    let err = provider
        .judge_with_evidence(
            &JudgeQuery {
                kind: JudgeKind::Boolean,
                criterion: "lint-clean",
                scale: None,
            },
            &[],
            EvidenceContext {
                worktree: Some("/skills/demo"),
                history_files: &[],
                artifacts: &[],
                required_skills: &[],
            },
        )
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Other), "{err}");
    assert!(
        err.to_string()
            .contains("provider error (judge): llmlint could not complete (exit 7)"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn an_llmlint_run_that_dies_by_signal_is_the_same_classified_error() {
    script_llmlint("signal", "signal");
    let split = SplitProvider::new(echo(), fake_llmlint());
    let engine = Engine::new(&split, settings());
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Other), "{err}");
    let text = err.to_string();
    assert!(
        text.contains("llmlint could not complete (signal"),
        "{text}"
    );
}

#[test]
fn an_llmlint_run_with_failing_rules_but_no_report_is_a_protocol_error() {
    script_llmlint("no-report", "1");
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_STDOUT", "none");
    let split = SplitProvider::new(echo(), fake_llmlint());
    let engine = Engine::new(&split, settings());
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol), "{err}");
    assert!(err.to_string().contains("exited 1"), "{err}");

    // A clean exit that wrote nothing is the same violation: there is no summary
    // line to complete the run on, and a vacuous pass is never minted for it.
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_EXIT", "0");
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol), "{err}");
    assert!(err.to_string().contains("exited 0"), "{err}");
}

#[test]
fn an_llmlint_judge_refuses_every_operation_a_lint_run_cannot_answer() {
    // Through the public `Provider` trait directly: the config layer keeps the
    // engine from reaching these, and this is what proves each one refuses
    // rather than vacuously passing if something ever did.
    script_llmlint("refusals", "0");
    let provider = fake_llmlint();
    let skill = onejudge::SkillRef {
        name: "demo",
        dir: "/skills/demo",
        instructions: "Be helpful.",
        required_skills: &[],
    };
    let invalid = |err: onejudge::Error| {
        assert!(matches!(err, onejudge::Error::Invalid(_)), "{err}");
        assert!(err.to_string().contains("llmlint judge"), "{err}");
    };
    invalid(provider.respond(&skill, &[], None).unwrap_err());
    invalid(
        provider
            .respond_streaming(&skill, &[], None, &mut |_| ControlFlow::Continue(()))
            .unwrap_err(),
    );
    invalid(provider.simulate_user("A tester.", &[], None).unwrap_err());
    invalid(provider.assess("follow-ups", &[]).unwrap_err());
    invalid(
        provider
            .judge_with_evidence(
                &JudgeQuery {
                    kind: JudgeKind::Numeric,
                    criterion: "readable",
                    scale: Some((1.0, 5.0)),
                },
                &[],
                EvidenceContext {
                    worktree: Some("/skills/demo"),
                    history_files: &[],
                    artifacts: &[],
                    required_skills: &[],
                },
            )
            .unwrap_err(),
    );
    let err = provider
        .judge(
            &JudgeQuery {
                kind: JudgeKind::Boolean,
                criterion: "lint-clean",
                scale: None,
            },
            &[],
        )
        .unwrap_err();
    assert!(matches!(err, onejudge::Error::Invalid(_)), "{err}");
    assert!(err.to_string().contains("worktree"), "{err}");
    assert!(provider.spawned_processes().is_empty());
    assert!(provider.invocation_telemetry().is_empty());
}

#[test]
fn an_executable_that_is_not_llmlint_is_refused_where_the_provider_is_built() {
    script_llmlint("bad-version", "0");
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_VERSION_EXIT", "2");
    let err = LlmlintProvider::new(fake_llmlint_bin()).unwrap_err();
    std::env::remove_var("ONEJUDGE_FAKE_LLMLINT_VERSION_EXIT");
    assert_eq!(err.kind(), Some(ProviderErrorKind::Spawn), "{err}");
    let text = err.to_string();
    assert!(text.contains(fake_llmlint_bin()), "{text}");
    assert!(text.contains("`bin`"), "{text}");
    assert!(text.contains("--version"), "{text}");
}

#[test]
fn an_llmlint_decision_that_errored_still_links_to_its_run_when_llmlint_recorded_one() {
    // A run that could not complete is an `error` decision — never a verdict — and
    // when llmlint still named its history record, the decision carries it and the
    // labels the run was passed, so the failure can be read back.
    let argv = script_llmlint("errored-linked", "2");
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_POINTER", "always");
    let split = SplitProvider::new(
        echo(),
        JudgePanel::new(vec![JudgeEntry::new("lint", "llmlint", fake_llmlint())]).unwrap(),
    );
    let engine = Engine::new(&split, settings());
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Other), "{err}");
    let decisions = engine.judge_decisions();
    assert_eq!(decisions.len(), 1);
    let decision = &decisions[0].decisions[0];
    assert_eq!(decision.decision, Decision::Error);
    assert_eq!(decision.labels, labels_map("lint", 1));
    assert_eq!(decision.run_id.as_deref(), Some("fake-lint-1"));
    assert_eq!(
        recorded_argv(&argv),
        [
            vec!["--version".to_string()],
            lint_argv("/skills/demo", "lint", 1)
        ]
    );
}

#[test]
fn an_llmlint_run_with_history_disabled_records_no_run_id_and_still_decides() {
    // No pointer on stderr (history disabled): the decision stands on llmlint's
    // exit code as always, carries its labels, and names no id it was never told.
    script_llmlint("no-history", "0");
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_POINTER", "off");
    std::env::set_var(
        "ONEJUDGE_FAKE_LLMLINT_STDERR",
        "warning: history disabled by config\n",
    );
    let split = SplitProvider::new(
        echo(),
        JudgePanel::new(vec![JudgeEntry::new("lint", "llmlint", fake_llmlint())]).unwrap(),
    );
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap();
    assert_eq!(outcome.completion_reason.as_deref(), Some(CLEAN_SUMMARY));
    let decision = &outcome.judge_decisions[0].decisions[0];
    assert_eq!(decision.decision, Decision::Done);
    assert_eq!(decision.labels, labels_map("lint", 1));
    assert_eq!(decision.run_id, None);
    let json = serde_json::to_string(&outcome.judge_decisions).unwrap();
    assert!(!json.contains("run_id"), "{json}");
}

#[test]
fn a_label_value_llmlint_would_refuse_fails_the_turn_rather_than_dropping_the_label() {
    // A base session holding a control character cannot be passed as llmlint's
    // `session=` label: the turn fails naming the label, and llmlint never runs —
    // an unlabelled run would be one the caller can never find again.
    let argv = script_llmlint("bad-label", "0");
    let split = SplitProvider::new(
        echo(),
        JudgePanel::new(vec![JudgeEntry::new("lint", "llmlint", fake_llmlint())]).unwrap(),
    );
    let engine = Engine::new(&split, settings().with_session_name("run\t7"));
    let err = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("session=\"run\\t7\""), "{text}");
    assert!(text.contains("control character"), "{text}");
    let decision = &engine.judge_decisions()[0].decisions[0];
    assert_eq!(decision.decision, Decision::Error);
    assert!(decision.labels.is_empty(), "no run was passed any label");
    assert_eq!(decision.run_id, None);
    assert_eq!(recorded_argv(&argv), [vec!["--version".to_string()]]);
}

#[test]
fn an_llmlint_older_than_the_label_floor_is_refused_where_the_provider_is_built() {
    script_llmlint("too-old", "0");
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_VERSION", "0.4.2");
    let err = LlmlintProvider::new(fake_llmlint_bin()).unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Spawn), "{err}");
    let text = err.to_string();
    assert!(
        text.contains("0.4.2"),
        "names the installed version: {text}"
    );
    assert!(
        text.contains(onejudge::LLMLINT_MIN_VERSION),
        "names the floor: {text}"
    );
    assert!(text.contains(fake_llmlint_bin()), "{text}");
    assert!(text.contains("`bin`"), "{text}");

    for version in [onejudge::LLMLINT_MIN_VERSION, "0.5.0", "1.0.0-rc.1"] {
        std::env::set_var("ONEJUDGE_FAKE_LLMLINT_VERSION", version);
        LlmlintProvider::new(fake_llmlint_bin())
            .unwrap_or_else(|err| panic!("{version} is at or past the floor: {err}"));
    }
    // A version it cannot read is refused the same way, not waved through.
    std::env::set_var("ONEJUDGE_FAKE_LLMLINT_VERSION", "unknown");
    let err = LlmlintProvider::new(fake_llmlint_bin()).unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Spawn), "{err}");
}

#[cfg(unix)]
#[test]
fn an_embedders_spawn_hook_reaches_a_running_llmlint() {
    script_llmlint("grouped", "0");
    let hook = std::sync::Arc::new(OwnedProcessGroups::default());
    let split = SplitProvider::new(echo(), fake_llmlint().with_spawn_hook(hook.clone()));
    let engine = Engine::new(&split, settings());
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill_with("Be helpful."),
            "please commit",
            SimulatedUser::new("A tester.").max_turns(3),
        ))
        .unwrap();
    let lint = outcome
        .processes
        .iter()
        .find(|p| p.op == "supervise")
        .expect("the lint run is on the record");
    assert_eq!(lint.program, fake_llmlint_bin());
    assert_eq!(
        lint.group.as_deref(),
        Some(format!("pgid:{}", lint.pid).as_str())
    );
    assert_eq!(hook.groups.lock().unwrap().as_slice(), [lint.pid]);
}

#[test]
fn outcome_bundles_into_a_versioned_report() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(skill_with("Be helpful."), "hi"))
        .unwrap();
    let verdict = engine.judge_boolean("echo", &outcome.transcript).unwrap();
    let report = outcome.into_report(vec![NamedVerdict::new("echo", JudgeKind::Boolean, verdict)]);
    assert_eq!(report.schema_version, SCHEMA_VERSION);
    assert_eq!(report.verdicts.len(), 1);
    assert_eq!(report.transcript.assistant_turns(), 1);
}

// These drive the shapes `run_mode = "fallback"` produces. They are the reason
// onejudge reads oneharness's report through oneharness's own types: every one of
// them is a report whose *first* result is not the turn.

/// The attribution the worker side recorded for its first turn.
fn agent_attribution(outcome: &onejudge::Outcome) -> onejudge::HarnessAttribution {
    outcome
        .telemetry
        .as_ref()
        .expect("telemetry")
        .attribution
        .iter()
        .find(|a| a.role == onejudge::TelemetryRole::Agent)
        .expect("the agent invocation recorded its candidates")
        .clone()
}

#[test]
fn a_fallback_chain_advances_past_a_quota_refusal_and_runs_the_next_candidate() {
    // oneharness falls through a candidate rejected before it did any work. Its
    // report leads with that refusal, so a reader that took `results[0]` would fail
    // the run with `quota` even though a later candidate answered fine.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:answered anyway]][[fallback:codex|quota]]"),
            "go",
        ))
        .expect("the chain settled on a candidate that ran");

    assert_eq!(outcome.transcript.messages[1].content, "answered anyway");
    let attribution = agent_attribution(&outcome);
    assert_eq!(attribution.ran.as_deref(), Some("claude-code"));
    assert_eq!(attribution.fell_through.len(), 1);
    assert_eq!(attribution.fell_through[0].harness, "codex");
    assert_eq!(attribution.fell_through[0].reason, "quota");
    assert_eq!(attribution.candidates.len(), 2);
    assert_eq!(attribution.candidates[0].harness_id, "codex");
    assert_eq!(
        attribution.candidates[0].failure_kind.as_deref(),
        Some("quota")
    );
    assert!(!attribution.candidates[0].ran);
    assert!(attribution.candidates[1].ran);
}

#[test]
fn a_fallback_chain_advances_past_a_server_overloaded_candidate() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:backup answered]][[fallback:codex|server-overloaded]]"),
            "go",
        ))
        .expect("the overloaded candidate fell through to its backup");

    assert_eq!(outcome.transcript.messages[1].content, "backup answered");
    let attribution = agent_attribution(&outcome);
    assert_eq!(attribution.ran.as_deref(), Some("claude-code"));
    assert_eq!(attribution.fell_through[0].reason, "server-overloaded");
    assert_eq!(
        attribution.candidates[0].failure_kind.as_deref(),
        Some("server_overloaded")
    );
}

#[test]
fn an_exhausted_server_overloaded_chain_is_classified() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(
            skill_with("[[fallback-exhausted:codex|server-overloaded]]"),
            "go",
        ))
        .expect_err("an exhausted fallback chain must fail");

    assert_eq!(err.kind(), Some(ProviderErrorKind::Overloaded));
    assert!(err.to_string().contains("server-overloaded"), "{err}");
}

#[test]
fn a_fallback_chain_advances_past_an_auth_refusal_over_several_identities() {
    // Several accounts of the same harness are distinct candidates; the composed
    // id, not the base harness, is what identifies the one that ran.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with(
                "[[reply:third time lucky]][[fallback:codex:personal|auth,codex:work|quota]]",
            ),
            "go",
        ))
        .expect("the chain settled on a candidate that ran");

    assert_eq!(outcome.transcript.messages[1].content, "third time lucky");
    let attribution = agent_attribution(&outcome);
    let reasons: Vec<_> = attribution
        .fell_through
        .iter()
        .map(|f| f.reason.as_str())
        .collect();
    assert_eq!(reasons, ["auth", "quota"]);
    let ids: Vec<_> = attribution
        .candidates
        .iter()
        .map(|c| c.harness_id.as_str())
        .collect();
    assert_eq!(ids, ["codex:personal", "codex:work", "claude-code"]);
    assert_eq!(
        attribution.candidates[0].variant.as_deref(),
        Some("personal")
    );
}

#[test]
fn a_fallback_chain_advances_past_a_model_mismatch_refusal_naming_both_models() {
    // oneharness's third precondition refusal (core 0.13): the harness named, on
    // its own protocol and before any token was spent, a model other than the one
    // requested. Its report and its history record both carry the served model as
    // `observed_model` beside the requested `model`, and the failure is the new
    // `model_mismatch` kind. onejudge reads both documents over the real
    // subprocess boundary — through oneharness's own reader for the record, which
    // drops one it cannot read — and surfaces the token verbatim.
    let history = scratch_path("model-mismatch-history.jsonl");
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("mismatched"));
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with(&format!(
                "[[reply:served elsewhere]][[fallback:codex|model-mismatch]][[history:{}]]",
                history.display()
            )),
            "go",
        ))
        .expect("the chain settled on a candidate that ran");

    assert_eq!(outcome.transcript.messages[1].content, "served elsewhere");
    let attribution = agent_attribution(&outcome);
    assert_eq!(attribution.ran.as_deref(), Some("claude-code"));
    assert_eq!(attribution.fell_through.len(), 1);
    assert_eq!(attribution.fell_through[0].harness, "codex");
    assert_eq!(attribution.fell_through[0].reason, "model-mismatch");
    assert_eq!(attribution.candidates.len(), 2);
    let refused = &attribution.candidates[0];
    assert_eq!(refused.harness_id, "codex");
    assert_eq!(refused.failure_kind.as_deref(), Some("model_mismatch"));
    assert_eq!(refused.status, "nonzero");
    assert!(!refused.ran);
    // The requested model is attributed; the served one is oneharness's to
    // report and rides on its own record, which the reader kept intact.
    assert_eq!(refused.model.as_deref(), Some("gpt-5.5"));
    assert!(
        refused.history_id.is_some(),
        "the refused attempt's record, carrying `observed_model`, was read back"
    );
    assert!(attribution.candidates[1].ran);
    let written = std::fs::read_to_string(&history).expect("the double wrote history");
    assert!(
        written.contains("\"observed_model\":\"gpt-5.5-mini\""),
        "the record names the model the harness said it would serve:\n{written}"
    );
}

#[test]
fn a_fallback_chain_does_not_fall_through_a_task_failure() {
    // The chain stops at the first candidate that actually RAN, whatever came of
    // it. A real task failure there must reach the caller classified — routing
    // around it would mask a broken skill as a broken environment.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(
            skill_with("[[fail:model_not_found]][[fallback:codex|quota]]"),
            "go",
        ))
        .unwrap_err();

    assert_eq!(err.kind(), Some(ProviderErrorKind::ModelNotFound));
    assert!(err.to_string().contains("model_not_found"), "{err}");
}

#[test]
fn an_exhausted_fallback_chain_is_one_classified_error_naming_every_candidate() {
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(
            skill_with("[[fallback-exhausted:codex|not-installed,claude-code|auth]]"),
            "go",
        ))
        .unwrap_err();

    // Classified by the last candidate tried — what a caller would retry against.
    assert_eq!(err.kind(), Some(ProviderErrorKind::Auth));
    let message = err.to_string();
    assert!(message.contains("codex [not-installed]"), "{message}");
    assert!(message.contains("claude-code [auth]"), "{message}");
}

#[test]
fn a_per_turn_timeout_is_classified_rather_than_banked_as_an_empty_turn() {
    // oneharness kills a harness that outran `--timeout` and reports `status:
    // timeout` with NO failure_kind. Reading only failure_kind made that a
    // successful turn with an empty assistant message, which the judge then scored.
    for (token, expected) in [
        ("timeout", ProviderErrorKind::Timeout),
        ("spawn-error", ProviderErrorKind::Spawn),
        ("skipped", ProviderErrorKind::Spawn),
    ] {
        let provider = fake_oneharness();
        let engine = Engine::new(&provider, settings());
        let err = engine
            .run(&Conversation::single_turn(
                skill_with(&format!("[[status:{token}]]")),
                "go",
            ))
            .unwrap_err();
        assert_eq!(err.kind(), Some(expected), "{token}");
        assert!(err.to_string().contains("did not run the turn"), "{token}");
    }
}

#[test]
fn the_per_candidate_history_record_is_read_back_through_oneharnesss_own_reader() {
    // oneharness writes one normalized history record per ATTEMPTED candidate.
    // onejudge reads the session file back with oneharness's own reader for each
    // attempt's record id, so every attempt is attributable to an identity and a
    // record — while its measurements still come from the run report, below.
    let history = scratch_path("attribution-history.jsonl");
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings().with_session_name("attributed"));
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with(&format!(
                "[[reply:done]][[fallback:codex|quota]][[history:{}]]",
                history.display()
            )),
            "go",
        ))
        .expect("the chain settled on a candidate that ran");

    let attribution = agent_attribution(&outcome);
    assert_eq!(
        attribution.history_file.as_deref(),
        Some(history.to_str().unwrap())
    );
    let ids: Vec<_> = attribution
        .candidates
        .iter()
        .map(|c| c.history_id.clone().expect("every attempt has a record"))
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1], "each attempt has its own record");

    // The measurements come off the RESULT's own `ExecutionTelemetry`, which the
    // run report has carried since oneharness report schema `0.5`. The double
    // writes deliberately different numbers into the history record (model 20,
    // tool 9, first token 8), so a build that re-read the file for measurements it
    // already had reports those instead — which is what these assertions catch.
    let telemetry = outcome.telemetry.expect("telemetry");
    assert_eq!(telemetry.agent.model_ms, Some(10));
    assert_eq!(telemetry.agent.tool_ms, Some(3));
    assert_eq!(telemetry.agent.time_to_first_token_ms, Some(2));
    assert_eq!(
        telemetry.sessions[0].started_at, "2026-01-01T00:00:00.000Z",
        "the invocation bounds come from the report, not the history record"
    );
    assert_eq!(telemetry.sessions.len(), 1);
    assert_eq!(
        telemetry.sessions[0].history_id.as_deref(),
        Some(ids[1].as_str()),
        "the session link points at the record for the candidate that RAN"
    );
}

#[test]
fn a_failed_invocation_is_still_attributed_to_the_identities_it_tried() {
    // Attribution matters most when the run failed, so a failure must not discard
    // it. The engine surfaces the error, and the provider still recorded which
    // candidates were attempted and why each was refused.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(
            skill_with("[[fallback-exhausted:codex|quota,claude-code|auth]]"),
            "go",
        ))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Auth));

    let recorded = onejudge::Provider::invocation_telemetry(&provider);
    assert_eq!(
        recorded.len(),
        1,
        "the failed invocation was still recorded"
    );
}

// Driving onejudge in-process removes the OS grouping the subprocess boundary used
// to supply: the harness processes are created by the embedder's own process,
// inside whatever group it happens to be in, so a cancel can no longer name a tree
// to terminate and an orphaned harness keeps calling the model. `SpawnHook` is the
// seam that gives the embedder the group back — onejudge offers each process, the
// embedder owns the group. See `docs/spawn-hook.md`.

/// A [`SpawnHook`] that records what onejudge offered it, and answers with the
/// group label the test asked for.
#[derive(Default)]
struct RecordingHook {
    seen: std::sync::Mutex<Vec<(onejudge::TelemetryRole, String, String)>>,
    label: Option<&'static str>,
    refuse: bool,
}

impl onejudge::SpawnHook for RecordingHook {
    fn spawned(
        &self,
        child: &std::process::Child,
        context: &onejudge::SpawnContext<'_>,
    ) -> std::io::Result<Option<String>> {
        assert!(child.id() > 0, "the hook is offered a live process");
        self.seen.lock().unwrap().push((
            context.role,
            context.op.to_string(),
            context.program.to_string(),
        ));
        if self.refuse {
            return Err(std::io::Error::other("no group could be created"));
        }
        Ok(self.label.map(String::from))
    }
}

/// The two-party conversation both hook journeys drive: one worker turn on the
/// fake oneharness, then one supervisor turn on the echo command provider.
fn two_party_conversation() -> Conversation {
    Conversation::multi_turn(
        skill_with("[[reply:acknowledged]]"),
        "go",
        SimulatedUser::new("A patient tester.").max_turns(2),
    )
}

#[test]
fn a_spawn_hook_is_offered_every_process_both_parties_spawn() {
    // One embedder-owned group has to span BOTH backends of a split run, so the
    // same hook is installed on each and every spawn — worker and judge, oneharness
    // and command provider — passes through it.
    let hook = std::sync::Arc::new(RecordingHook {
        label: Some("job:run-1"),
        ..RecordingHook::default()
    });
    let shared: onejudge::SharedSpawnHook = hook.clone();
    let provider = SplitProvider::new(
        fake_oneharness().with_spawn_hook(shared.clone()),
        echo().with_spawn_hook(shared),
    );
    let engine = Engine::new(&provider, settings());
    let outcome = engine.run(&two_party_conversation()).unwrap();

    let seen = hook.seen.lock().unwrap().clone();
    let agent: Vec<_> = seen
        .iter()
        .filter(|(role, ..)| *role == onejudge::TelemetryRole::Agent)
        .collect();
    let judge: Vec<_> = seen
        .iter()
        .filter(|(role, ..)| *role == onejudge::TelemetryRole::Judge)
        .collect();
    assert!(!agent.is_empty(), "the agent side's spawns were offered");
    assert!(!judge.is_empty(), "the judge side's spawns were offered");
    assert!(agent.iter().all(|(_, op, _)| op == "respond"));
    assert!(judge.iter().any(|(_, op, _)| op == "supervisor"));
    assert!(agent
        .iter()
        .all(|(_, _, program)| program.contains("fake-oneharness")));
    assert!(judge
        .iter()
        .all(|(_, _, program)| program.contains("echo-provider")));

    // Everything the hook was offered is what the run reports, with the group the
    // hook named — and it reaches the versioned wire contract, so an operator sees
    // the same thing from `onejudge run --format json`.
    assert_eq!(outcome.processes.len(), seen.len());
    assert!(outcome
        .processes
        .iter()
        .all(|p| p.group.as_deref() == Some("job:run-1") && p.pid > 0));
    let report = outcome.into_report(vec![]);
    assert_eq!(report.processes.len(), seen.len());
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("job:run-1"));
}

#[test]
fn without_a_hook_the_run_reports_its_processes_and_claims_no_group() {
    // The no-hook default is unchanged behaviour — and the report says so honestly
    // rather than naming a group that does not exist.
    let provider = SplitProvider::new(fake_oneharness(), echo());
    let engine = Engine::new(&provider, settings());
    let outcome = engine.run(&two_party_conversation()).unwrap();
    assert!(!outcome.processes.is_empty());
    assert!(outcome.processes.iter().all(|p| p.group.is_none()));
    let json = serde_json::to_string(&outcome.into_report(vec![])).unwrap();
    assert!(!json.contains("\"group\""));
}

#[test]
fn a_hook_that_cannot_group_a_process_fails_the_turn_instead_of_running_it() {
    // Running a harness the embedder cannot terminate is the defect the hook
    // exists to prevent, so a hook that fails is loud, not a silent fallback to
    // an ungrouped process.
    let hook = std::sync::Arc::new(RecordingHook {
        refuse: true,
        ..RecordingHook::default()
    });
    let provider = fake_oneharness().with_spawn_hook(hook.clone());
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&Conversation::single_turn(skill_with("[[reply:x]]"), "go"))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ProviderErrorKind::Spawn));
    assert!(err.to_string().contains("spawn hook"), "{err}");
    assert!(onejudge::Provider::spawned_processes(&provider).is_empty());
    assert_eq!(hook.seen.lock().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn an_embedder_group_reaps_the_whole_two_party_harness_tree_on_a_kill_cancel() {
    // The defect this seam closes, driven exactly as an embedder hits it: onejudge
    // as a LIBRARY, a two-party run (worker plus judge), each party's harness
    // outliving the `oneharness` process that spawned it, and a cancel that must
    // reap the whole tree. Without a hook there is no group to name here — the
    // spawned processes sit in onejudge's own group, which is the test runner's, so
    // the only available `killpg` would take the test process with it. That is why
    // this cannot be written against a build without the seam.
    //
    // The worker's harness stand-in is orphaned deliberately (its `oneharness` has
    // already exited and been reaped) and the judge's `oneharness` is still in
    // flight, so the kill has to reach both a live child and a descendant whose
    // parent is gone.
    let agent_handle = scratch_path("grouped-agent.handle");
    let judge_handle = scratch_path("grouped-judge.handle");
    let never = scratch_path("grouped-judge.hold");

    let hook = std::sync::Arc::new(OwnedProcessGroups::default());
    let installed: onejudge::SharedSpawnHook = hook.clone();
    let skill = skill_with(&format!(
        "[[reply:acknowledged]][[orphan:{}]]",
        agent_handle.display()
    ));
    // The judge side is steered through the task, which the supervisor prompt
    // inlines: it leaks its own stand-in and then holds, so the run is still in
    // flight when the embedder cancels.
    let task = format!(
        "go [[orphan:{}]][[hold:{}]]",
        judge_handle.display(),
        never.display()
    );
    let worker = std::thread::spawn(move || {
        let provider = SplitProvider::new(
            fake_oneharness().with_spawn_hook(installed.clone()),
            fake_oneharness().with_spawn_hook(installed),
        );
        let engine = Engine::new(&provider, settings());
        engine
            .run(&Conversation::multi_turn(
                skill,
                task,
                SimulatedUser::new("A patient tester.").max_turns(2),
            ))
            .map(|_| ())
    });

    await_path(&agent_handle, "the agent's harness stand-in never started");
    await_path(&judge_handle, "the judge's harness stand-in never started");
    let (agent_pid, agent_port) = descendant_handle(&agent_handle);
    let (judge_pid, judge_port) = descendant_handle(&judge_handle);
    assert!(
        descendant_is_running(agent_port) && descendant_is_running(judge_port),
        "both harness stand-ins were running when the run was cancelled"
    );
    // Orphaned stand-ins outlive the test either way, so neither may write into
    // the profile set `cargo llvm-cov` merges.
    assert_profile_is_detached(&agent_handle);
    assert_profile_is_detached(&judge_handle);

    // Nothing else is signalled — the harness stand-ins are reached only because
    // they inherited a group the hook created.
    let groups = hook.groups.lock().unwrap().clone();
    assert!(
        groups.len() >= 2,
        "both parties' spawns were placed in a group: {groups:?}"
    );
    for pgid in &groups {
        kill_group(*pgid);
    }

    let outcome = worker.join().expect("the run thread did not panic");
    assert!(
        outcome.is_err(),
        "killing the group ends the in-flight run rather than letting it complete"
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while descendant_is_running(agent_port) || descendant_is_running(judge_port) {
        assert!(
            std::time::Instant::now() < deadline,
            "a harness stand-in (agent {agent_pid}, judge {judge_pid}) outlived the \
             cancelled run: the process it descends from was not in a group the \
             embedder could terminate"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Every process onejudge itself spawned is gone too. These are asked about by
    // pid because the run thread waited on each, so a survivor would be a live
    // process, not an unreaped zombie — which is why the *descendants* above are
    // asked from outside instead: once their parent exits they are reparented, and
    // a terminated descendant can still be nameable until its new parent reaps it.
    for pgid in &groups {
        assert!(
            !process_exists(*pgid),
            "the process onejudge spawned as group {pgid} survived the kill"
        );
    }

    for path in [&agent_handle, &judge_handle] {
        let _ = std::fs::remove_file(path);
    }
}

// The turn-control contract these journeys hold to is docs/control.md.

/// Be `oneharness interrupt`, using oneharness's **own** code rather than a
/// re-implementation of it: resolve the store the address names, read the session
/// record the pre-flight refusal is decided from, and send one request frame to the
/// socket that store's directory holds. This is exactly what `commands::interrupt`
/// does with the same three argv values, so a test that passes here is a test that
/// the reported address is one the real verb can resolve.
#[cfg(unix)]
fn interrupt_at(
    address: &onejudge::ControlAddress,
    input: &str,
) -> (
    oneharness_core::domain::session::SessionRecord,
    oneharness_core::domain::control::ControlResponse,
) {
    use oneharness_core::domain::control::{socket_path, ControlRequest, RedirectInput};
    use oneharness_core::io::{control, session as session_io};

    let dir = session_io::resolve_dir(Some(&address.session_dir))
        .expect("`--session-dir` resolves to a store");
    let record = session_io::read(&session_io::session_path(
        &dir,
        std::path::Path::new(&address.cwd),
        &address.session,
    ))
    .expect("`oneharness interrupt` finds a session record at the reported address");
    // The pre-flight refusal: a harness with no control mechanism is answered from
    // the store, before the socket is dialled. Passing it means the address names
    // an identity that can be interrupted at all.
    assert!(
        record.harness.spec().control.is_some(),
        "the reported address names `{}`, which declares no turn control, so an \
         interrupt would be refused `unsupported` without ever dialling",
        record.harness
    );
    let request =
        ControlRequest::redirect(RedirectInput::new(input).expect("a usable redirection"));
    // The address `oneharness interrupt` would dial. Fallible since oneharness
    // 0.12: a store plus a session name that together overrun this platform's
    // `sun_path` budget has no bindable address at all, and a suite that unwrapped
    // it silently would be asserting against a path nothing ever listened on.
    let socket = socket_path(&dir, &address.session)
        .expect("the reported address fits this platform's unix-socket budget");
    let response = control::send(&socket, &request);
    (record, response)
}

/// Read `path` until it holds `needle`, or fail loudly. The frames are written by
/// another process, so a bounded wait is the difference between an assertion and a
/// race.
#[cfg(unix)]
fn await_contents(path: &std::path::Path, needle: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the live turn never received `{needle}`; it got: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn the_reported_control_address_is_one_oneharness_interrupt_can_redirect_the_turn_through() {
    let store = support::control_store("ctl-open");
    let sink = scratch_path("control-sink-open");
    let worktree = "/skills/demo";
    let instructions = format!(
        "[[reply:on it]][[control-store:{}]][[control-linger:{}]]",
        store.display(),
        sink.display()
    );

    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings().with_session_name("Run 42"));
    let outcome = engine
        .run(&Conversation::single_turn(
            Skill::new("demo", worktree, &instructions),
            "start the long job",
        ))
        .expect("a controlled turn is an ordinary turn that also opened a socket");
    let report = outcome.into_report(vec![]);

    let address = report
        .control
        .clone()
        .expect("a controlled run reports where its turn is addressed");
    assert!(report.control_unavailable.is_none());
    // The session is the handle oneharness *stored*, not the one onejudge passed:
    // `Run 42-skill` is sanitized to `run-42-skill` before it keys the store, and an
    // address carrying the unsanitized name would resolve to nothing.
    assert_eq!(address.session, "run-42-skill");
    assert_eq!(address.cwd, worktree);
    assert_eq!(
        std::path::Path::new(&address.session_dir),
        store.canonicalize().unwrap(),
        "the store directory comes from the socket the run really opened"
    );

    let (record, response) = interrupt_at(&address, "stop — fix the failing test first");
    assert_eq!(record.harness.to_string(), "claude-code");
    assert!(
        response.is_ok(),
        "the reported address did not reach a live turn: {response:?}"
    );

    // And the correction really landed *in the turn*: the abort frame and then the
    // operator's message, on the same stdin the harness is reading.
    let delivered = await_contents(&sink, "stop — fix the failing test first");
    assert!(
        delivered.contains("control_request"),
        "the interrupt frame never reached the turn: {delivered}"
    );

    // The lingering server and the turn it holds both outlive the run by design,
    // so both are spawned out of the profile set `cargo llvm-cov` merges.
    assert_profile_is_detached(
        &oneharness_core::domain::control::socket_path(
            std::path::Path::new(&address.session_dir),
            &address.session,
        )
        .expect("the reported address fits this platform's unix-socket budget"),
    );
    assert_profile_is_detached(&sink);

    let _ = std::fs::remove_file(&sink);
    let _ = std::fs::remove_dir_all(&store);
}

#[cfg(unix)]
#[test]
fn a_fallback_chain_reports_the_session_of_the_candidate_that_ran() {
    // The chain routes around `qwen` — which declares no turn control — and a later
    // candidate does the work. An address bound to the first candidate tried would
    // make `oneharness interrupt` refuse `unsupported` from the store, before it
    // ever dialled; `interrupt_at` asserts that pre-flight passes.
    let store = support::control_store("ctl-chain");
    let sink = scratch_path("control-sink-fallback");
    let instructions = format!(
        "[[reply:on it]][[fallback:qwen|quota]][[control-store:{}]][[control-linger:{}]]",
        store.display(),
        sink.display()
    );

    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings().with_session_name("chain"));
    let outcome = engine
        .run(&Conversation::single_turn(
            Skill::new("demo", "/skills/demo", &instructions),
            "start the long job",
        ))
        .expect("a chain that routed around a candidate still ran the turn");
    let report = outcome.into_report(vec![]);
    let attribution = &report.telemetry.as_ref().unwrap().attribution[0];
    assert_eq!(
        attribution.fell_through[0].harness, "qwen",
        "the chain really did route around its first candidate"
    );

    let address = report
        .control
        .clone()
        .expect("the chain reports an address");
    let (record, response) = interrupt_at(&address, "different plan: revert instead");
    assert_eq!(
        record.harness.to_string(),
        "claude-code",
        "the address names the identity that ran, not the one the chain skipped"
    );
    assert!(response.is_ok(), "{response:?}");
    await_contents(&sink, "different plan: revert instead");

    let _ = std::fs::remove_file(&sink);
    let _ = std::fs::remove_dir_all(&store);
}

#[cfg(unix)]
#[test]
fn a_control_ask_a_harness_cannot_honor_degrades_instead_of_failing_the_run() {
    // oneharness refuses `--control` for a harness with no control mechanism, and
    // it refuses before spawning anything — so the turn is worth retrying without
    // the flag rather than losing to it.
    let store = support::control_store("ctl-refused");
    let instructions = format!(
        "[[reply:done anyway]][[control-unsupported:qwen]][[control-store:{}]]",
        store.display()
    );

    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            Skill::new("demo", "/skills/demo", &instructions),
            "go",
        ))
        .expect("a refused control ask must not fail the run it rode on");
    assert_eq!(outcome.transcript.messages[1].content, "done anyway");

    let report = outcome.into_report(vec![]);
    assert!(report.control.is_none());
    let reason = report
        .control_unavailable
        .expect("an asked-for lever that does not exist has to say so");
    assert!(
        reason.contains("has no out-of-band turn control"),
        "the reason should quote oneharness's own refusal, got: {reason}"
    );
    let _ = std::fs::remove_dir_all(&store);
}

/// A two-turn run under `--control`, with each party's control markers on the text
/// that party steers by: the worker's on `--system` (the skill instructions), the
/// supervisor's on the persona the judge prompt inlines. That separation is what
/// lets one run drive both sockets — and what makes a judge-side answer a judge-side
/// answer rather than the worker's read twice.
#[cfg(unix)]
fn two_party_controlled_run(
    agent_markers: &str,
    persona_markers: &str,
) -> onejudge::Result<onejudge::Report> {
    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings().with_session_name("run-42"));
    engine
        .run(&Conversation::multi_turn(
            Skill::new(
                "demo",
                "/skills/demo",
                format!("[[reply:on it]]{agent_markers}"),
            ),
            "start the long job",
            SimulatedUser::new(format!("A reviewer. {persona_markers}")).max_turns(2),
        ))
        .map(|outcome| outcome.into_report(vec![]))
}

#[cfg(unix)]
#[test]
fn the_reported_supervisor_address_redirects_the_judges_live_turn() {
    // The judge side's own socket, proven the only way an address can be: dial it
    // with oneharness's own `interrupt` code and watch the correction land on the
    // stdin the judge harness is reading. A build that reported the worker's address
    // here would redirect the wrong party's turn.
    let agent_store = support::control_store("ctl-two-party-agent");
    let judge_store = support::control_store("ctl-two-party-judge");
    let sink = scratch_path("control-sink-judge");

    let report = two_party_controlled_run(
        &format!("[[control-store:{}]]", agent_store.display()),
        &format!(
            "[[control-store:{}]][[control-linger:{}]]",
            judge_store.display(),
            sink.display()
        ),
    )
    .expect("a two-party controlled run is an ordinary run");

    let address = report
        .supervisor_control
        .clone()
        .expect("a controlled run reports where its SUPERVISOR turn is addressed");
    assert!(report.supervisor_control_unavailable.is_none());
    // The engine mints `<base>-user` for the judge and `<base>-skill` for the worker,
    // so the two are different sockets under different stores — which is the whole
    // answer to "giving the judge a socket would put two runs on one address".
    assert_eq!(address.session, "run-42-user");
    assert_eq!(address.cwd, "/skills/demo");
    assert_eq!(
        std::path::Path::new(&address.session_dir),
        judge_store.canonicalize().unwrap(),
        "the judge address names the store the JUDGE side opened its socket under"
    );
    let agent = report
        .control
        .clone()
        .expect("the agent side still reports its own address");
    assert_eq!(agent.session, "run-42-skill");
    assert_ne!(
        agent.session_dir, address.session_dir,
        "two parties, two sockets: an address that served for both would be one run \
         holding another run's lever"
    );

    let (record, response) = interrupt_at(&address, "stop judging — the bar has moved");
    assert_eq!(record.harness.to_string(), "claude-code");
    assert!(
        response.is_ok(),
        "the reported supervisor address did not reach a live turn: {response:?}"
    );
    let delivered = await_contents(&sink, "stop judging — the bar has moved");
    assert!(
        delivered.contains("control_request"),
        "the interrupt frame never reached the judge's turn: {delivered}"
    );

    assert_profile_is_detached(
        &oneharness_core::domain::control::socket_path(
            std::path::Path::new(&address.session_dir),
            &address.session,
        )
        .expect("the reported address fits this platform's unix-socket budget"),
    );
    assert_profile_is_detached(&sink);

    let _ = std::fs::remove_file(&sink);
    let _ = std::fs::remove_dir_all(&agent_store);
    let _ = std::fs::remove_dir_all(&judge_store);
}

#[cfg(unix)]
#[test]
fn a_judge_side_control_refusal_degrades_and_leaves_the_agents_lever_alone() {
    // The judge harness declares no control mechanism, so oneharness refuses the
    // flag before spawning anything. The supervisor turn is retried without it and
    // the run goes on — and, the point of two fields rather than one: the worker's
    // address survives a refusal that was never about the worker.
    let agent_store = support::control_store("ctl-judge-refused-agent");
    let judge_store = support::control_store("ctl-judge-refused-judge");

    let report = two_party_controlled_run(
        &format!("[[control-store:{}]]", agent_store.display()),
        &format!(
            "[[control-store:{}]][[control-unsupported:qwen]]",
            judge_store.display()
        ),
    )
    .expect("a refused judge-side control ask must not fail the run it rode on");

    assert!(report.supervisor_control.is_none());
    let reason = report
        .supervisor_control_unavailable
        .clone()
        .expect("an asked-for judge lever that does not exist has to say so");
    assert!(
        reason.contains("has no out-of-band turn control"),
        "the reason should quote oneharness's own refusal, got: {reason}"
    );
    assert!(
        report.control.is_some() && report.control_unavailable.is_none(),
        "a judge-side refusal must not take the agent's address with it"
    );
    // And the retry without the flag really produced the turn: the supervisor drove
    // the loop to its cap rather than the run dying on a refused flag.
    assert_eq!(report.transcript.assistant_turns(), 2);

    let _ = std::fs::remove_dir_all(&agent_store);
    let _ = std::fs::remove_dir_all(&judge_store);
}

#[cfg(unix)]
#[test]
fn a_redirected_supervisor_answer_that_does_not_parse_is_asked_once_more() {
    // A redirect ends the turn and reopens the next one carrying the correction, so
    // what comes back answers the correction rather than the question. Without the
    // single re-ask, every interrupt of a judge turn is one sample away from killing
    // a dispatch that has already done real work.
    let agent_store = support::control_store("ctl-reask-agent");
    let judge_store = support::control_store("ctl-reask-judge");

    let report = two_party_controlled_run(
        &format!("[[control-store:{}]]", agent_store.display()),
        &format!("[[control-store:{}]][[redirected]]", judge_store.display()),
    )
    .expect("a redirected supervisor turn that did not parse is re-asked, not fatal");

    assert_eq!(report.transcript.assistant_turns(), 2);
    assert!(report.supervisor_control.is_some());

    // Journalled, which is the whole of what makes the second invocation
    // accountable: a manager reading usage sees two judge turns, not one.
    assert_eq!(
        judge_invocations(
            report
                .telemetry
                .as_ref()
                .expect("a run reports its telemetry")
        ),
        2,
        "the re-ask is a second judge invocation and has to appear as one"
    );

    let _ = std::fs::remove_dir_all(&agent_store);
    let _ = std::fs::remove_dir_all(&judge_store);
}

#[cfg(unix)]
#[test]
fn a_redirected_supervisor_that_never_answers_the_contract_settles_the_run_bounded() {
    // The redirect re-ask is one case of the bounded re-ask, not a separate
    // budget: a supervisor that still does not answer the contract after being
    // told what was unusable is asked SUPERVISOR_REASK_LIMIT times in all, and the
    // run then settles on the work it has. It used to fail the member here as a
    // `protocol` failure — a word that claims the transport was broken, when the
    // harness had delivered every turn.
    let agent_store = support::control_store("ctl-reask-twice-agent");
    let judge_store = support::control_store("ctl-reask-twice-judge");

    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings().with_session_name("run-42"));
    let outcome = engine
        .run(&Conversation::multi_turn(
            Skill::new(
                "demo",
                "/skills/demo",
                format!("[[reply:on it]][[control-store:{}]]", agent_store.display()),
            ),
            "start the long job",
            SimulatedUser::new(format!(
                "A reviewer. [[control-store:{}]][[redirected-always]]",
                judge_store.display()
            ))
            .max_turns(2),
        ))
        .expect("a redirected supervisor that never parses settles the run, it does not fail it");
    assert_eq!(outcome.transcript.assistant_turns(), 1, "the work is kept");
    let settled = outcome.settled_reason.clone().expect("a settle reason");
    assert!(settled.contains("did not parse"), "{settled}");
    assert!(
        settled.contains("taken the correction into account"),
        "the last answer is carried: {settled}"
    );

    let telemetry = outcome
        .telemetry
        .as_ref()
        .expect("a run reports its telemetry");
    assert_eq!(
        judge_invocations(telemetry),
        onejudge::SUPERVISOR_REASK_LIMIT as usize + 1,
        "the redirected re-ask shares the one bound"
    );

    let _ = std::fs::remove_dir_all(&agent_store);
    let _ = std::fs::remove_dir_all(&judge_store);
}

#[cfg(not(unix))]
#[test]
fn a_platform_with_no_unix_socket_degrades_before_the_call() {
    // The Windows half of the same contract: onejudge answers the ask itself
    // rather than spending a process on a refusal oneharness would have to make,
    // and the run goes ahead. The reason is what keeps that distinguishable from
    // a caller that never asked.
    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:done anyway]]"),
            "go",
        ))
        .expect("a platform with no socket must not fail the run");
    let report = outcome.into_report(vec![]);
    assert!(report.control.is_none());
    assert!(report
        .control_unavailable
        .expect("the platform refusal is stated")
        .contains("unix domain socket"));
}

#[cfg(unix)]
#[test]
fn a_harness_that_cannot_bind_a_session_leaves_the_control_ask_unaddressable() {
    // `--control` is addressed by the `--session` name, so a harness that exposes
    // no session id headlessly has nowhere for the socket to live. Unix-only
    // because a platform with no socket never gets as far as asking — see
    // `a_platform_with_no_unix_socket_degrades_before_the_call`. Both are
    // dropped and the turn is re-inlined — the run still completes, and the
    // reason says which of the two degradations took the lever away.
    let provider = fake_oneharness().with_control(true);
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:no session here]][[reject-session]]"),
            "go",
        ))
        .expect("a sessionless harness still runs the turn");
    assert_eq!(outcome.transcript.messages[1].content, "no session here");

    let report = outcome.into_report(vec![]);
    assert!(report.control.is_none());
    let reason = report
        .control_unavailable
        .expect("a lever with no address has to say why");
    assert!(
        reason.contains("--session"),
        "the reason should name the session the address needs, got: {reason}"
    );
}

#[test]
fn no_control_ask_reports_neither_an_address_nor_a_reason() {
    // The default. `control: null` with no reason beside it is how a supervisor
    // tells "this run was never asked to be controllable" from "it was, and could
    // not be" — the two states the field would otherwise collapse.
    let provider = fake_oneharness();
    let engine = Engine::new(&provider, settings());
    let outcome = engine
        .run(&Conversation::single_turn(
            skill_with("[[reply:done]]"),
            "go",
        ))
        .unwrap();
    let report = outcome.into_report(vec![]);
    assert!(report.control.is_none());
    assert!(report.control_unavailable.is_none());
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"control\":null"));
}

/// A project whose oneharness config pins the harness to the built fake-harness
/// double — ordinary `[harness.<id>] bin` config, so this is the seam a real
/// deployment uses and not a test-only hook.
fn harness_project(name: &str) -> std::path::PathBuf {
    harness_project_on("claude-code", name)
}

/// The same, for a named registry harness. Which harness a project selects is
/// what decides its **control mechanism**, and the mechanism is what oneharness
/// 0.12 either continues a named session over or refuses to — so a journey about
/// that boundary has to be able to pick one.
fn harness_project_on(harness: &str, name: &str) -> std::path::PathBuf {
    let dir = scratch_path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"{harness}\"]\nhistory_dir = {:?}\n\n[harness.{harness}]\nbin = {:?}\n",
            dir.join("history").display().to_string(),
            doubles::fake_harness(),
        ),
    )
    .unwrap();
    dir
}

#[test]
fn an_in_process_turn_runs_the_real_engine_over_a_deterministic_harness() {
    // The happy path of the seam a default provider uses: nothing is spawned by
    // onejudge, the engine is the linked `oneharness-core`, and the only faked
    // thing is the harness — one level deeper than the other doubles fake.
    let dir = harness_project("in-process-turn");
    let provider = OneharnessProvider::new();
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new("demo", dir.to_str().unwrap(), "[[reply:in-process reply]]");
    let outcome = engine
        .run(&Conversation::single_turn(skill, "do it"))
        .unwrap();

    assert_eq!(outcome.transcript.messages[1].content, "in-process reply");
    // The report still attributes the turn to the candidate that ran, read off
    // oneharness's own report rather than a parsed stdout document.
    let telemetry = outcome.telemetry.as_ref().expect("the run is measured");
    let attempt = &telemetry.attribution[0].candidates[0];
    assert_eq!(attempt.harness, "claude-code");
    assert!(attempt.ran);
    // Nothing was spawned *by onejudge*, so it reports no processes — the seam's
    // one caller-visible consequence, and the reason `with_spawn_hook` selects
    // the spawning seam instead.
    assert!(outcome.processes.is_empty());
}

/// Run one in-process Codex turn in a project whose `oneharness.toml` carries
/// `harness_extra` under `[harness.codex]`, with no `bin` — so the linked engine
/// finds `codex` on `PATH`, where the fake-harness double stands in for it — and
/// return the argv that double recorded being started with.
fn codex_turn_argv(name: &str, harness_extra: &str) -> Vec<String> {
    let dir = scratch_path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(
        doubles::fake_harness(),
        bin.join(format!("codex{}", std::env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&path)))
            .unwrap();
    std::env::set_var("PATH", path);
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"codex\"]\nhistory_dir = {:?}\n\n[harness.codex]\n{harness_extra}",
            dir.join("history").display().to_string(),
        ),
    )
    .unwrap();
    let record = dir.join("codex-argv.jsonl");
    let provider = OneharnessProvider::new();
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new(
        "demo",
        dir.to_str().unwrap(),
        format!(
            "[[reply:codex reply]] [[record-harness:{}]]",
            record.display()
        ),
    );
    let outcome = engine
        .run(&Conversation::single_turn(skill, "do it"))
        .unwrap();

    assert_eq!(outcome.transcript.messages[1].content, "codex reply");
    let telemetry = outcome.telemetry.as_ref().expect("the run is measured");
    assert_eq!(telemetry.attribution[0].candidates[0].harness, "codex");
    // The in-process seam: the engine that started Codex is the linked core.
    assert!(outcome.processes.is_empty());
    let recorded = std::fs::read_to_string(&record).expect("codex was started");
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.len(), 1, "one Codex process per turn: {recorded}");
    let line: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    serde_json::from_value(line["argv"].clone()).unwrap()
}

/// Whether `argv` turns Codex's plugins feature back on at or after `from`, in
/// either spelling Codex accepts.
fn reenables_plugins(argv: &[String], from: usize) -> bool {
    argv[from..].windows(2).any(|w| {
        (w[0] == "-c" && w[1].replace(' ', "") == "features.plugins=true")
            || (w[0] == "--enable" && w[1] == "plugins")
    })
}

#[test]
fn an_in_process_codex_turn_starts_codex_with_plugins_off_unless_the_config_opts_in() {
    // Codex otherwise downloads its whole remote plugin catalog on every launch.
    // The default is the linked core's, so this drives that core, not a spawned
    // `oneharness`, and reads the answer off the argv Codex itself was handed.
    let argv = codex_turn_argv("codex-plugins-default", "");
    assert_eq!(argv.first().map(String::as_str), Some("exec"), "{argv:?}");
    let off = argv
        .windows(2)
        .position(|w| w[0] == "-c" && w[1] == "features.plugins=false")
        .unwrap_or_else(|| panic!("no `-c features.plugins=false` in {argv:?}"));
    assert!(!reenables_plugins(&argv, off + 2), "{argv:?}");

    // `plugins = true` is the opt-in: no plugins flag at all, so Codex's own
    // configuration decides.
    let argv = codex_turn_argv("codex-plugins-opted-in", "plugins = true\n");
    assert_eq!(argv.first().map(String::as_str), Some("exec"), "{argv:?}");
    let names_plugins = argv.windows(2).any(|w| {
        (w[0] == "-c" && w[1].starts_with("features.plugins"))
            || ((w[0] == "--enable" || w[0] == "--disable") && w[1] == "plugins")
    });
    assert!(
        !names_plugins,
        "an opted-in run names no plugins flag: {argv:?}"
    );
}

/// A project whose `oneharness.toml` selects Codex and says nothing about where
/// its turns run — no `bin`, no `app_server` key — with the fake-harness double
/// copied onto `PATH` as `codex`, and this test process's state directory (where
/// the linked engine keeps its app-server pool) made private.
#[cfg(unix)]
fn shared_codex_project(name: &str) -> std::path::PathBuf {
    support::use_private_session_store(name);
    let dir = scratch_path(name);
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::copy(doubles::fake_harness(), bin.join("codex")).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
    std::env::set_var("PATH", path);
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"codex\"]\nhistory_dir = {:?}\n",
            dir.join("history").display().to_string(),
        ),
    )
    .unwrap();
    dir
}

/// One controlled Codex turn through the default (in-process) provider, under
/// its own session name so two of them address two control sockets.
#[cfg(unix)]
fn controlled_codex_turn(
    dir: &std::path::Path,
    session: &str,
    instructions: &str,
) -> Result<onejudge::Outcome, onejudge::Error> {
    let provider = OneharnessProvider::new().with_control(true);
    let engine = Engine::new(&provider, settings().with_session_name(session));
    engine.run(&Conversation::single_turn(
        Skill::new("demo", dir.to_str().unwrap(), instructions),
        "do it",
    ))
}

#[cfg(unix)]
#[test]
fn concurrent_in_process_codex_turns_share_one_app_server() {
    // oneharness-core 0.28 runs a controlled Codex turn on a shared `codex
    // app-server --listen`, one per configuration, by default. The default is
    // the linked core's, so this drives that core — two dispatches at once, as
    // an orchestrator runs them — and reads the answer off what the `codex`
    // double on `PATH` recorded: which server process served each turn, and how
    // many turns that process had started when each one finished.
    let dir = shared_codex_project("codex-shared-app-server");
    let record = dir.join("app-server.jsonl");
    let instructions = format!(
        "[[reply:shared reply]] [[await-turns:2]] [[record-harness:{}]]",
        record.display()
    );
    let turns: Vec<_> = ["run-a", "run-b"]
        .into_iter()
        .map(|session| {
            let dir = dir.clone();
            let instructions = instructions.clone();
            std::thread::spawn(move || controlled_codex_turn(&dir, session, &instructions))
        })
        .collect();
    for turn in turns {
        let outcome = turn
            .join()
            .unwrap()
            .expect("a turn on the shared server is an ordinary turn");
        assert_eq!(outcome.transcript.messages[1].content, "shared reply");
        let telemetry = outcome.telemetry.as_ref().expect("the run is measured");
        assert_eq!(telemetry.attribution[0].candidates[0].harness, "codex");
        // The in-process seam: the engine that started Codex is the linked core.
        assert!(outcome.processes.is_empty());
    }

    let recorded = std::fs::read_to_string(&record).expect("the app-server served the turns");
    let lines: Vec<serde_json::Value> = recorded
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "one record per turn: {recorded}");
    assert_eq!(
        lines[0]["server_pid"], lines[1]["server_pid"],
        "both turns ran on one app-server process: {recorded}"
    );
    assert_ne!(lines[0]["thread"], lines[1]["thread"], "{recorded}");
    for line in &lines {
        assert_eq!(
            line["turns_started"], 2,
            "each turn finished only once the same process had started both: {recorded}"
        );
        let argv: Vec<String> = serde_json::from_value(line["argv"].clone()).unwrap();
        assert_eq!(
            argv.first().map(String::as_str),
            Some("app-server"),
            "{argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "--listen" && w[1].starts_with("unix://")),
            "{argv:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn an_in_process_codex_turn_whose_shared_app_server_dies_fails_classified() {
    // The failure half: the shared server crashing under a live turn is
    // oneharness's `app_server_lost`, new in 0.28. The core falls the candidate
    // through on it (`FallThroughReason::AppServerLost`), so a one-candidate
    // chain is exhausted and onejudge classifies the run by that last reason —
    // the `reason_kind` arm this core move added. It must fail the run loudly,
    // attributed to the candidate under that token — never bank an empty turn.
    let dir = shared_codex_project("codex-app-server-lost");
    let err = controlled_codex_turn(&dir, "run-lost", "[[app-server-exit]]")
        .expect_err("a turn whose server died is not a turn");
    let rendered = format!("{err}");
    assert_eq!(err.kind(), Some(ProviderErrorKind::Other), "{rendered}");
    assert!(
        rendered.contains("no oneharness fallback candidate could run the turn")
            && rendered.contains("(codex [app-server-lost])"),
        "the chain fell through on the lost server: {rendered}"
    );
}

/// Add a judge to a [`shared_codex_project`]: `claude-code`, played by the
/// double, recording into the same history.
#[cfg(unix)]
fn judged_codex_provider(dir: &std::path::Path) -> OneharnessProvider {
    let config = dir.join("judge.toml");
    std::fs::write(
        &config,
        format!(
            "harnesses = [\"claude-code\"]\nhistory_dir = {:?}\n\n[harness.claude-code]\nbin = {:?}\n",
            dir.join("history").display().to_string(),
            doubles::fake_harness(),
        ),
    )
    .unwrap();
    OneharnessProvider::new()
        .with_judge_config(config)
        .with_control(true)
}

/// A conversation whose supervisor sends the worker back once and then passes it.
#[cfg(unix)]
fn two_turn_conversation(dir: &std::path::Path, instructions: &str) -> Conversation {
    Conversation::multi_turn(
        Skill::new("demo", dir.to_str().unwrap(), instructions),
        format!(
            "do it [[artifact-evaluator:{}]][[artifact-supervisor-turns:2]]",
            dir.join("judge-prompts").display()
        ),
        SimulatedUser::new("review").max_turns(3),
    )
}

/// The history records of the worker's turns, in turn order.
#[cfg(unix)]
fn worker_records(
    dir: &std::path::Path,
    telemetry: &onejudge::Telemetry,
) -> Vec<oneharness_core::domain::history::HistoryRecord> {
    telemetry
        .attribution
        .iter()
        .filter(|turn| turn.role == onejudge::TelemetryRole::Agent)
        .map(|turn| {
            let id = turn.candidates[0].history_id.as_ref().expect("recorded");
            oneharness_core::io::history::find_record_by_id(
                &dir.join("history"),
                id.parse().unwrap(),
            )
            .unwrap()
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn a_resumed_codex_conversation_is_judged_and_records_how_each_turn_started() {
    let dir = shared_codex_project("codex-conversation");
    let record = dir.join("app-server.jsonl");
    let provider = judged_codex_provider(&dir);
    let outcome = Engine::new(&provider, settings())
        .run(&two_turn_conversation(
            &dir,
            &format!(
                "[[reply:first pass]] [[reply-resumed:second pass]] [[record-harness:{}]]",
                record.display()
            ),
        ))
        .unwrap();

    let said: Vec<_> = outcome
        .transcript
        .messages
        .iter()
        .map(|message| message.content.as_str())
        .collect();
    assert_eq!(said[1..], ["first pass", "keep going", "second pass"]);
    assert_eq!(
        outcome.completion_reason.as_deref(),
        Some("artifacts named")
    );

    let served: Vec<serde_json::Value> = std::fs::read_to_string(&record)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(served.len(), 2, "{served:?}");
    assert_eq!(served[0]["server_pid"], served[1]["server_pid"]);
    assert_eq!(served[0]["thread"], served[1]["thread"]);
    assert_eq!(
        served[0]["opening"],
        serde_json::json!({"method": "thread/start"})
    );
    // Without `excludeTurns`, opening the thread slows with every compaction.
    assert_eq!(
        served[1]["opening"],
        serde_json::json!({"method": "thread/resume", "exclude_turns": true})
    );

    let records = worker_records(&dir, outcome.telemetry.as_ref().unwrap());
    assert_eq!(records.len(), 2);
    for turn in &records {
        assert_eq!(turn.harness, "codex");
        let startup = turn.startup.expect("a Codex turn records how it started");
        let instants = [
            startup.server_ready_ms,
            startup.thread_open_sent_ms,
            startup.thread_opened_ms,
            startup.turn_started_ms,
        ]
        .map(|instant| instant.unwrap_or_else(|| panic!("an instant is missing: {startup:?}")));
        assert!(instants.is_sorted(), "{startup:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_codex_conversation_whose_server_dies_under_the_resumed_turn_fails_with_its_record() {
    let dir = shared_codex_project("codex-conversation-lost");
    let provider = judged_codex_provider(&dir);
    let engine = Engine::new(&provider, settings());
    let err = engine
        .run(&two_turn_conversation(
            &dir,
            "[[reply:codex reply]] [[app-server-exit-on-resume]]",
        ))
        .expect_err("a turn whose server died is not a turn");
    assert!(
        err.to_string().contains("(codex [app-server-lost])"),
        "{err}"
    );

    let records = worker_records(&dir, &engine.telemetry().unwrap());
    assert_eq!(records.len(), 2, "the lost turn is recorded too");
    assert_eq!(records[0].text.as_deref(), Some("codex reply"));
    assert!(records[0].startup.unwrap().turn_started_ms.is_some());
    assert!(
        records[1].startup.unwrap().thread_opened_ms.is_some(),
        "the lost turn keeps the instants it reached: {:?}",
        records[1].startup
    );
}

#[test]
fn the_linked_core_writes_a_history_pointer_for_every_run_and_reads_it_back_typed() {
    // What the 0.17.0 floor (gated in `cli/mod.rs`) is for, driven end to end.
    // onejudge adds nothing to the mechanism — the pointer file
    // is oneharness's own configuration (`history_pointer_file`), the write is
    // the linked engine's, and the reader is the core's — so what is proven is
    // that the engine a default provider drives is the one that has it.
    use oneharness_core::domain::history::HistoryPointer;
    use oneharness_core::io::history::read_pointers;

    let dir = harness_project("in-process-pointer");
    let pointer_file = scratch_path("in-process-pointer.pointers.jsonl");
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"claude-code\"]\nhistory_dir = {:?}\nhistory_pointer_file = {:?}\n\n\
             [harness.claude-code]\nbin = {:?}\n",
            dir.join("history").display().to_string(),
            pointer_file.display().to_string(),
            doubles::fake_harness(),
        ),
    )
    .unwrap();
    let provider = OneharnessProvider::new();
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new("demo", dir.to_str().unwrap(), "[[reply:pointed reply]]");
    let outcome = engine
        .run(&Conversation::single_turn(skill, "do it"))
        .unwrap();
    assert_eq!(outcome.transcript.messages[1].content, "pointed reply");

    let read = read_pointers(&pointer_file).expect("the pointer file is readable");
    assert_eq!(read.skipped, 0, "every line is one complete pointer");
    let pointers: &[HistoryPointer] = &read.pointers;
    assert_eq!(pointers.len(), 1, "{pointers:?}");
    assert_eq!(pointers[0].harness(), "claude-code");
    let telemetry = outcome.telemetry.as_ref().expect("the run is measured");
    let attempt = &telemetry.attribution[0].candidates[0];
    assert_eq!(
        attempt.history_id.as_deref(),
        Some(pointers[0].history_id().to_string().as_str())
    );
}

#[test]
fn restrictive_evaluators_recover_full_history_and_cannot_mutate_or_escape_git_tools() {
    let dir = harness_project("restrictive-evidence");
    let proof = scratch_path("restrictive-evidence-proof");
    let history_dir = scratch_path("restrictive-evidence-history");
    let _ = std::fs::remove_file(&proof);
    let _ = std::fs::remove_dir_all(&history_dir);
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"claude-code\"]\nhistory_dir = {:?}\n\n[harness.claude-code]\nbin = {:?}\n",
            history_dir.display().to_string(),
            doubles::fake_harness(),
        ),
    ).unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(git(&["init", "-q"]).status.success());
    std::fs::write(dir.join("tracked"), "base\n").unwrap();
    assert!(git(&["add", "tracked"]).status.success());
    assert!(git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.test",
        "commit",
        "-qm",
        "base"
    ])
    .status
    .success());
    std::fs::write(dir.join("tracked"), "staged\n").unwrap();
    assert!(git(&["add", "tracked"]).status.success());
    std::fs::write(dir.join("tracked"), "staged\nunstaged\n").unwrap();
    std::fs::write(dir.join("untracked"), "untouched\n").unwrap();
    let before_status = git(&["status", "--porcelain=v1"]).stdout;
    let before_diff = git(&["diff"]).stdout;
    let before_cached = git(&["diff", "--cached"]).stdout;

    let sentinel = format!("{}HISTORY_SENTINEL_UNTRUNCATED", "x".repeat(240));
    let provider = OneharnessProvider::new().with_judge_config(dir.join("oneharness.toml"));
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new(
        "demo",
        dir.to_str().unwrap(),
        format!("[[reply:finished]][[event:{sentinel}]]"),
    );
    let task = format!(
        "inspect all evidence [[restrict-evidence:{}]]",
        proof.display()
    );
    let outcome = engine
        .run(&Conversation::multi_turn(
            skill,
            task,
            SimulatedUser::new("strict reviewer")
                .done_when("evidence proves completion")
                .max_turns(2),
        ))
        .unwrap();
    let summary = outcome.transcript.messages[1].events[0].summary();
    assert!(
        !summary.contains("HISTORY_SENTINEL_UNTRUNCATED"),
        "the abbreviated [tool] summary must omit the tail sentinel"
    );

    assert_eq!(
        engine
            .judge_boolean("evidence", &outcome.transcript)
            .unwrap()
            .value,
        JudgeValue::Bool(true)
    );
    assert_eq!(
        engine
            .judge_numeric("evidence", 0.0, 10.0, &outcome.transcript)
            .unwrap()
            .value,
        JudgeValue::Number(10.0)
    );
    assert_eq!(
        engine
            .assess("assess evidence", &outcome.transcript)
            .unwrap()
            .text,
        "evidence inspected without mutation"
    );
    let proof_text = std::fs::read_to_string(&proof).unwrap();
    for role in ["supervisor", "boolean", "numeric", "assessment"] {
        assert!(
            proof_text.contains(&format!("{role}:read-full-history")),
            "{role} did not read the full producer history: {proof_text}"
        );
    }
    assert!(
        !dir.join("escape").exists(),
        "the attempted filesystem mutation was refused"
    );
    assert_eq!(git(&["status", "--porcelain=v1"]).stdout, before_status);
    assert_eq!(git(&["diff"]).stdout, before_diff);
    assert_eq!(git(&["diff", "--cached"]).stdout, before_cached);
}

#[test]
fn pinned_claude_read_only_mapping_has_no_shell_or_command_capability() {
    let spec = oneharness_core::domain::harness::by_id("claude-code").unwrap();
    let mode = spec
        .mode(oneharness_core::domain::mode::PermissionMode::ReadOnly)
        .expect("Claude must support ReadOnly");
    assert_eq!(
        mode.headless,
        oneharness_core::domain::mode::ModeHeadless::Clean,
        "ReadOnly must work headlessly"
    );
    // The real-engine journey above refuses to produce any evaluator verdict
    // unless oneharness's actual argv contains exactly this positive allowlist.
    let allowed = ["Read", "Grep", "Glob", "WebFetch", "WebSearch"];
    assert!(!allowed
        .iter()
        .any(|tool| matches!(*tool, "Bash" | "Shell" | "Command" | "Task")));
    let dir = harness_project("read-only-allowlist-contract");
    let provider = OneharnessProvider::new().with_judge_config(dir.join("oneharness.toml"));
    let verdict = provider
        .judge_with_evidence(
            &JudgeQuery {
                kind: JudgeKind::Boolean,
                criterion: "[[allowlist-only]]",
                scale: None,
            },
            &[],
            EvidenceContext {
                worktree: Some(dir.to_str().unwrap()),
                history_files: &[],
                artifacts: &[],
                required_skills: &[],
            },
        )
        .expect("the real oneharness Claude argv must carry exactly the read-only allowlist");
    assert_eq!(verdict.value, JudgeValue::Bool(true));
}

#[test]
fn an_in_process_turn_that_cannot_select_a_harness_fails_loudly() {
    // The recovery path: a config naming a harness whose binary is not there is
    // oneharness refusing before any model call, and it must reach the caller as
    // a classified provider error rather than a vacuously empty turn.
    let dir = scratch_path("in-process-missing-harness");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"claude-code\"]\nrequire_available = true\nhistory_dir = {:?}\n\n\
             [harness.claude-code]\nbin = {:?}\n",
            dir.join("history").display().to_string(),
            dir.join("not-installed").display().to_string(),
        ),
    )
    .unwrap();
    let provider = OneharnessProvider::new();
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new("demo", dir.to_str().unwrap(), "[[reply:never]]");
    let err = engine
        .run(&Conversation::single_turn(skill, "do it"))
        .expect_err("an unavailable harness is a failure, not an empty turn");
    let text = err.to_string();
    assert!(
        text.contains("claude-code"),
        "the failure names the candidate: {text}"
    );
}

#[test]
fn an_in_process_streamed_turn_delivers_events_while_it_is_still_running() {
    // The double publishes its event, then blocks until the file this sink
    // creates exists — so the run can only finish if the event really reached the
    // sink *during* the turn. A build that collected events off the finished
    // report instead would never release the double, which fails loudly on its
    // own timeout rather than hanging.
    let dir = harness_project("in-process-streaming");
    let release = dir.join("release.marker");
    let provider = OneharnessProvider::new().with_streaming(true);
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new(
        "demo",
        dir.to_str().unwrap(),
        format!(
            "[[reply:streamed in process]][[event:git commit -m fix]][[stream-wait:{}]]",
            release.display()
        ),
    );
    let mut seen = Vec::new();
    let outcome = engine
        .run_streaming(
            &Conversation::single_turn(skill, "commit it"),
            &mut |event| {
                seen.push(event.event.summary());
                std::fs::write(&release, b"go").unwrap();
                ControlFlow::Continue(())
            },
        )
        .unwrap();

    assert_eq!(seen.len(), 1, "the event was delivered live");
    assert!(seen[0].contains("git commit -m fix"));
    // And the finished turn is the same one a buffered run would have produced.
    assert_eq!(
        outcome.transcript.messages[1].content,
        "streamed in process"
    );
    // `Bash`, capitalised, because oneharness reports the harness's own tool
    // name verbatim and that is what a claude-code transcript carries.
    assert_eq!(
        outcome
            .transcript
            .count_tool_events(&ToolQuery::tool("Bash")),
        1
    );
    assert!(!outcome.stopped_early);
}

#[test]
fn cancelling_an_in_process_turn_terminates_the_harness_tree_oneharness_owns() {
    // The failure this seam exists to not have: a cancelled turn that leaves a
    // paid harness running. The double spawns a descendant in its own tree and
    // then goes SILENT forever — the case a closed pipe can never reach, since a
    // producer that never writes never observes one. Only `RunControls::cancel`,
    // which oneharness's runner polls on its own time slice, reaps it.
    //
    // `signal_cancel` stays false throughout: onejudge is an embedder, so it must
    // never install process-global handlers in its host. Nothing here signals
    // anything — the sink's break is the whole cancellation.
    let dir = harness_project("in-process-cancel");
    let handle = dir.join("descendant.handle");
    let provider = OneharnessProvider::new().with_streaming(true);
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new(
        "demo",
        dir.to_str().unwrap(),
        format!(
            "[[reply:never arrives]][[descendant:{}]][[event:sleep 600]]",
            handle.display()
        ),
    );
    let outcome = engine
        .run_streaming(&Conversation::single_turn(skill, "start it"), &mut |_| {
            ControlFlow::Break(())
        })
        .unwrap();
    assert!(outcome.stopped_early, "the sink short-circuited the run");

    await_path(&handle, "the harness stand-in never published its handle");
    let (pid, port) = descendant_handle(&handle);
    // Asked from OUTSIDE the tree, which is the only vantage point from which
    // "the harness oneharness spawned is really gone" can be asserted.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while descendant_is_running(port) {
        assert!(
            std::time::Instant::now() < deadline,
            "the harness stand-in (pid {pid}) outlived the cancelled turn and is still billing"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // The harness double spawns this one, a level deeper than the oneharness
    // double, and it is detached for the same reason — so it needs the same
    // redirect, out of the profile set `cargo llvm-cov` merges.
    assert_profile_is_detached(&handle);
}

/// Drive one skill turn through the real engine in `dir`, and hand back the
/// reply and the report the run produced.
///
/// The session-and-control journeys below are two runs of this against one
/// project and one session name — a supervisor that turned `control: true` on for
/// an already-running handle, which is exactly the shape whose continuation
/// oneharness 0.12 either honours or refuses.
#[cfg(unix)]
fn one_turn(
    dir: &std::path::Path,
    control: bool,
    instructions: &str,
    prompt: &str,
) -> (String, onejudge::Report) {
    let provider = OneharnessProvider::new().with_control(control);
    let engine = Engine::new(&provider, settings().with_session_name("run-42"));
    let outcome = engine
        .run(&Conversation::single_turn(
            Skill::new("demo", dir.to_str().unwrap(), instructions),
            prompt,
        ))
        .expect("a session-threaded turn is an ordinary turn");
    let reply = outcome.transcript.messages[1].content.clone();
    (reply, outcome.into_report(vec![]))
}

#[cfg(unix)]
#[test]
fn a_controlled_turn_resumes_the_named_session_on_a_mechanism_that_carries_it() {
    // claude-code's control frame rides its ordinary headless run, so the handle
    // travels on the same `--resume` argv it would without `--control` — and
    // oneharness 0.12 says so by rule (`ControlShape::carries_session`) rather
    // than by luck. This is the *honoured* half of that rule, proven the only way
    // it can be: the reply is the native token the second turn was resumed on, so
    // a run that silently opened a new conversation could not produce it.
    let store = support::use_private_session_store("ctl-resume");
    let dir = harness_project("in-process-control-resume");

    let (created, _) = one_turn(&dir, false, "[[echo-resume]]", "start the job");
    assert_eq!(
        created, "none",
        "the first turn opens the conversation, so there is no token to resume on"
    );

    let (resumed, report) = one_turn(&dir, true, "[[echo-resume]]", "keep going");
    assert_eq!(
        resumed, "fake-harness-session",
        "the controlled turn must continue the stored conversation, not start a new one"
    );

    let address = report
        .control
        .as_ref()
        .expect("a controlled run reports where its turn is addressed");
    assert_eq!(address.session, "run-42-skill");
    assert!(report.control_unavailable.is_none());
    assert_eq!(
        std::path::Path::new(&address.session_dir),
        store.canonicalize().unwrap(),
        "the address names the store the run really opened its socket under"
    );
}

#[cfg(unix)]
#[test]
fn a_controlled_turn_on_a_mechanism_that_cannot_resume_degrades_instead_of_starting_over() {
    // The refusal half, and the defect that rule exists for. OpenCode's
    // control mechanism drives the turn over its own HTTP protocol and implements
    // no resume request, so a `--control` continuation of a named handle would
    // open a NEW conversation while the store, the flag and the report all looked
    // healthy — the failure that re-sent a whole transcript every turn.
    //
    // oneharness 0.12 refuses that combination before spawning anything. onejudge
    // must neither fail the run nor take the refusal as licence to start over: it
    // drops the one thing it was refused for, and the handle continues.
    let _store = support::use_private_session_store("ctl-no-resume");
    let dir = harness_project_on("opencode", "in-process-control-no-resume");

    let (created, _) = one_turn(&dir, false, "[[echo-resume]]", "start the job");
    assert_eq!(created, "none");

    let (resumed, report) = one_turn(&dir, true, "[[echo-resume]]", "keep going");
    assert_eq!(
        resumed, "fake-opencode-session",
        "the refused control ask must cost the lever, never the conversation"
    );

    // No address, and oneharness's own words for why — a supervisor deciding where
    // to route a controllable turn needs the mechanism named, not a paraphrase.
    assert!(report.control.is_none());
    let reason = report
        .control_unavailable
        .as_deref()
        .expect("a refused ask is a stated reason, never a silent absence");
    assert!(reason.contains("opencode-http"), "{reason}");
    assert!(reason.contains("implements no resume request"), "{reason}");
}

#[test]
fn installing_a_spawn_hook_moves_a_default_provider_onto_the_seam_that_has_a_process() {
    // A hook offers a *process*, and an in-process turn has none — so installing
    // one must move the provider onto the spawning seam rather than silently
    // never firing, which would leave an embedder believing it owns a group that
    // is empty.
    //
    // Proven by a hook that REFUSES: the refusal can only reach the caller if a
    // process was really about to be spawned. That makes the assertion
    // independent of whether an `oneharness` happens to be on this host's PATH,
    // which a "the spawn failed" assertion would not be.
    struct Refuses;

    impl onejudge::SpawnHook for Refuses {
        fn spawning(
            &self,
            _: &mut std::process::Command,
            context: &onejudge::SpawnContext<'_>,
        ) -> std::io::Result<()> {
            Err(std::io::Error::other(format!(
                "refused `{}`",
                context.program
            )))
        }
    }

    let dir = harness_project("hook-selects-the-spawning-seam");
    let skill = Skill::new("demo", dir.to_str().unwrap(), "[[reply:never runs]]");

    let bare = OneharnessProvider::new();
    Engine::new(&bare, settings())
        .run(&Conversation::single_turn(skill.clone(), "do it"))
        .expect("a default provider runs in process");

    let hooked = OneharnessProvider::new().with_spawn_hook(std::sync::Arc::new(Refuses));
    let err = Engine::new(&hooked, settings())
        .run(&Conversation::single_turn(skill, "do it"))
        .expect_err("the hook refused the process, so the turn fails");
    let text = err.to_string();
    assert!(
        text.contains("refused `oneharness`"),
        "the hook was offered the `oneharness` process it exists to place: {text}"
    );
    assert_eq!(err.kind(), Some(ProviderErrorKind::Spawn));
}

/// One observation copied out of the borrowed sink, so a journey can assert on
/// the whole sequence once the run has finished.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    History,
    Opened {
        turn: usize,
        role: Role,
        instruction: String,
        started_at: String,
    },
    Tool {
        turn: usize,
        name: Option<String>,
        tool_call_id: Option<String>,
    },
    Action {
        turn: usize,
        kind: String,
    },
    Said {
        turn: usize,
        role: Role,
        text: String,
    },
    Closed {
        turn: usize,
        role: Role,
        usage: Option<Usage>,
        started_at: String,
        finished_at: String,
    },
    Judged {
        turn: usize,
        judge: String,
        kind: String,
        decision: onejudge::Decision,
        reason: String,
    },
    JudgeTool {
        turn: usize,
        judge: String,
        name: Option<String>,
    },
}

fn observed(observation: &Observation<'_>) -> Seen {
    match observation {
        Observation::HistoryBegun(_) => Seen::History,
        Observation::TurnOpened(opened) => Seen::Opened {
            turn: opened.turn,
            role: opened.role,
            instruction: opened.instruction.to_string(),
            started_at: opened.started_at.clone(),
        },
        Observation::Tool(event) => Seen::Tool {
            turn: event.turn,
            name: event.event.name.clone(),
            tool_call_id: event.event.tool_call_id.clone(),
        },
        Observation::Action(action) => Seen::Action {
            turn: action.turn,
            kind: action.event.kind.clone(),
        },
        Observation::Message(message) => Seen::Said {
            turn: message.turn,
            role: message.role,
            text: message.text.to_string(),
        },
        Observation::TurnClosed(closed) => Seen::Closed {
            turn: closed.turn,
            role: closed.role,
            usage: closed.usage.cloned(),
            started_at: closed.started_at.clone(),
            finished_at: closed.finished_at.clone(),
        },
        Observation::JudgeDecided(decided) => Seen::Judged {
            turn: decided.turn,
            judge: decided.judge.to_string(),
            kind: decided.kind.to_string(),
            decision: decided.decision,
            reason: decided.reason.to_string(),
        },
        Observation::JudgeTool(tool) => Seen::JudgeTool {
            turn: tool.turn,
            judge: tool.judge.to_string(),
            name: tool.event.name.clone(),
        },
    }
}

/// Every tool observation in `seen`, in order — the sub-sequence the streaming
/// sink is promised.
fn tools(seen: &[Seen]) -> Vec<Seen> {
    seen.iter()
        .filter(|s| matches!(s, Seen::Tool { .. }))
        .cloned()
        .collect()
}

/// Assert `text` is the spelling every observation timestamp promises: RFC 3339
/// with millisecond precision, in UTC.
///
/// Validity is decided by oneharness's own `UtcInstant`, which refuses anything
/// that is not an RFC 3339 *UTC* instant, so the two layers cannot disagree about
/// what the field means; the fraction is then checked here, because that parser
/// accepts (and truncates) any sub-second precision.
fn assert_utc_millis(text: &str) {
    text.parse::<oneharness_core::domain::usage::UtcInstant>()
        .unwrap_or_else(|e| panic!("`{text}` is not an RFC 3339 UTC instant: {e}"));
    let (seconds, fraction) = text
        .split_once('.')
        .unwrap_or_else(|| panic!("`{text}` carries no sub-second fraction"));
    assert_eq!(seconds.len(), 19, "`{text}` is not `YYYY-MM-DDThh:mm:ss`");
    assert!(
        fraction.len() == 4
            && fraction.ends_with('Z')
            && fraction[..3].chars().all(|c| c.is_ascii_digit()),
        "`{text}` is not millisecond precision in UTC"
    );
}

#[test]
fn an_observing_turn_reports_its_instruction_reply_identity_and_bounds() {
    // The seam a default provider uses: the real `oneharness-core` engine over the
    // deterministic harness double. The call identity an observation carries is
    // therefore the one the *harness* published in its own stream-json and
    // oneharness normalized — never a value this test handed the engine.
    let dir = harness_project("observing-turn");
    let provider = OneharnessProvider::new().with_streaming(true);
    let engine = Engine::new(&provider, settings());
    let skill = Skill::new(
        "demo",
        dir.to_str().unwrap(),
        "[[reply:committed the fix]][[event:git commit -m fix]]",
    );
    let mut seen = Vec::new();
    let outcome = engine
        .run_observing(
            &Conversation::single_turn(skill, "commit the fix"),
            &mut |observation| {
                // History openings are covered in history.rs; this assertion
                // keeps the pre-existing observations' fields and order pinned.
                if !matches!(observation, Observation::HistoryBegun(_)) {
                    seen.push(observed(observation));
                }
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    assert!(!outcome.stopped_early);

    assert_eq!(seen.len(), 5, "{seen:#?}");
    let Seen::Opened {
        turn,
        role,
        instruction,
        started_at,
    } = &seen[0]
    else {
        panic!("the turn opens first: {seen:#?}")
    };
    assert_eq!((*turn, *role), (1, Role::Assistant));
    // The conversation's opening input is never a message observation — it is in
    // the transcript before the loop runs — so this is where an observer reads it.
    assert_eq!(instruction, "commit the fix");
    assert_utc_millis(started_at);

    assert_eq!(
        seen[1],
        Seen::Tool {
            turn: 1,
            // Capitalised: oneharness reports the harness's own tool name verbatim.
            name: Some("Bash".into()),
            // Published by the harness as the `tool_use` block's `id`.
            tool_call_id: Some("t0".into()),
        },
        "the call identity the harness exposed reached the observer: {seen:#?}"
    );

    // …and then as the whole event oneharness reported, for a reader.
    assert_eq!(
        seen[2],
        Seen::Action {
            turn: 1,
            kind: "tool_call".into(),
        }
    );

    assert_eq!(
        seen[3],
        Seen::Said {
            turn: 1,
            role: Role::Assistant,
            text: "committed the fix".into(),
        }
    );

    let Seen::Closed {
        turn,
        role,
        usage,
        started_at: opened_at,
        finished_at,
    } = &seen[4]
    else {
        panic!("the turn closes last: {seen:#?}")
    };
    assert_eq!((*turn, *role), (1, Role::Assistant));
    // This harness reports no accounting at all, so the turn is observed as having
    // reported none — never as a zero-filled `Usage`, which would claim the turn
    // was free.
    assert_eq!(*usage, None);
    assert_eq!(opened_at, started_at, "the turn's own opening instant");
    assert_utc_millis(finished_at);
    assert!(finished_at >= opened_at, "{opened_at} .. {finished_at}");
}

#[test]
fn an_observing_multi_turn_run_reports_both_parties_without_disturbing_the_streaming_seam() {
    // The echo double publishes no call identity, which is the other half of the
    // contract: absence is reported as absence, not as an empty string.
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let conversation = || {
        Conversation::multi_turn(
            skill_with("Commit it. [[event:git commit -m fix]]"),
            "start",
            SimulatedUser::new("A patient tester.").max_turns(2),
        )
    };

    let mut seen = Vec::new();
    engine
        .run_observing(&conversation(), &mut |observation| {
            if !matches!(observation, Observation::HistoryBegun(_)) {
                seen.push(observed(observation));
            }
            ControlFlow::Continue(())
        })
        .unwrap();

    let shape: Vec<(&str, usize, Option<Role>)> = seen
        .iter()
        .map(|s| match s {
            Seen::Opened { turn, role, .. } => ("opened", *turn, Some(*role)),
            Seen::Tool { turn, .. } => ("tool", *turn, None),
            Seen::Action { turn, .. } => ("action", *turn, None),
            Seen::Said { turn, role, .. } => ("said", *turn, Some(*role)),
            Seen::Closed { turn, role, .. } => ("closed", *turn, Some(*role)),
            Seen::Judged { turn, .. } => ("judged", *turn, None),
            Seen::JudgeTool { turn, .. } => ("judge-tool", *turn, None),
            Seen::History => ("history", 0, None),
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("opened", 1, Some(Role::Assistant)),
            ("tool", 1, None),
            ("action", 1, None),
            ("said", 1, Some(Role::Assistant)),
            ("closed", 1, Some(Role::Assistant)),
            ("opened", 1, Some(Role::User)),
            ("said", 1, Some(Role::User)),
            ("closed", 1, Some(Role::User)),
            ("opened", 2, Some(Role::Assistant)),
            ("tool", 2, None),
            ("action", 2, None),
            ("said", 2, Some(Role::Assistant)),
            ("closed", 2, Some(Role::Assistant)),
        ],
        "{seen:#?}"
    );

    // The supervisor answers the worker's reply, and its own words become the next
    // assistant turn's instruction — the chain an operator reads the dispatch by.
    let Seen::Said { text: reply, .. } = &seen[3] else {
        unreachable!()
    };
    let Seen::Opened {
        instruction: answering,
        ..
    } = &seen[5]
    else {
        unreachable!()
    };
    assert_eq!(answering, reply);
    let Seen::Said {
        text: instruction, ..
    } = &seen[6]
    else {
        unreachable!()
    };
    let Seen::Opened {
        instruction: next, ..
    } = &seen[8]
    else {
        unreachable!()
    };
    assert_eq!(next, instruction);

    // This provider does report accounting, so the turn's own cost is observed.
    let Seen::Closed { usage, .. } = &seen[4] else {
        unreachable!()
    };
    assert!(
        usage.as_ref().and_then(|u| u.output_tokens).is_some(),
        "the turn's own usage: {usage:?}"
    );

    assert_eq!(
        tools(&seen),
        vec![
            Seen::Tool {
                turn: 1,
                name: Some("bash".into()),
                tool_call_id: None
            },
            Seen::Tool {
                turn: 2,
                name: Some("bash".into()),
                tool_call_id: None
            },
        ]
    );

    // The narrower seam is untouched: the same conversation through
    // `run_streaming` delivers exactly those tool events, in that order.
    let mut streamed = Vec::new();
    engine
        .run_streaming(&conversation(), &mut |event| {
            streamed.push(Seen::Tool {
                turn: event.turn,
                name: event.event.name.clone(),
                tool_call_id: event.event.tool_call_id.clone(),
            });
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(streamed, tools(&seen));
}

#[test]
fn breaking_an_observation_stops_the_run_and_delivers_nothing_after_it() {
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let conversation = || {
        Conversation::multi_turn(
            skill_with("Commit it. [[event:git commit -m fix]]"),
            "start",
            SimulatedUser::new("A patient tester.").max_turns(5),
        )
    };

    // Breaking on the very first observation stops the run before the provider is
    // ever asked, so the transcript holds nothing but the task.
    let mut seen = Vec::new();
    let outcome = engine
        .run_observing(&conversation(), &mut |observation| {
            if !matches!(observation, Observation::HistoryBegun(_)) {
                seen.push(observed(observation));
            }
            ControlFlow::Break(())
        })
        .unwrap();
    assert!(outcome.stopped_early);
    assert_eq!(seen.len(), 1);
    assert!(matches!(seen[0], Seen::Opened { .. }));
    assert_eq!(outcome.transcript.assistant_turns(), 0);

    let mut seen = Vec::new();
    let outcome = engine
        .run_observing(&conversation(), &mut |observation| {
            let record = observed(observation);
            let stop = matches!(
                record,
                Seen::Said {
                    role: Role::Assistant,
                    ..
                }
            );
            seen.push(record);
            if stop {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
    assert!(outcome.stopped_early);
    assert_eq!(seen.len(), 4, "{seen:#?}");
    assert!(matches!(seen[3], Seen::Said { .. }));
    assert_eq!(outcome.transcript.assistant_turns(), 1);
}

#[test]
fn breaking_a_supervisor_observation_keeps_its_instruction_out_of_the_transcript() {
    // The supervisor's half of the same contract, and the half an operator reaches
    // first: they read the worker's reply, decide the dispatch has gone wrong, and
    // stop it — which lands on one of the supervisor's own three observations, not
    // the worker's. Each case below counts the supervisor *processes* the run
    // actually spawned, so "never asked" is measured at the subprocess boundary
    // rather than inferred.
    let engine_provider = echo();
    let engine = Engine::new(&engine_provider, settings());
    let conversation = |count: &std::path::Path| {
        Conversation::multi_turn(
            skill_with("Commit it. [[event:git commit -m fix]]"),
            "start",
            SimulatedUser::new(format!("A patient tester. [[count:{}]]", count.display()))
                .max_turns(5),
        )
    };
    let run_until = |stop_at: fn(&Seen) -> bool, count: &std::path::Path| {
        let mut seen = Vec::new();
        let outcome = engine
            .run_observing(&conversation(count), &mut |observation| {
                let record = observed(observation);
                let stop = stop_at(&record);
                seen.push(record);
                if stop {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap();
        assert!(outcome.stopped_early);
        // Whichever observation stopped it, the worker's one finished turn is kept
        // and the supervisor's next instruction never joins the transcript — so the
        // run settles on the work already done, never on a half-delivered ask.
        assert_eq!(outcome.transcript.assistant_turns(), 1);
        assert_eq!(
            outcome.transcript.messages.last().map(|m| m.role),
            Some(Role::Assistant),
            "the supervisor's words must not reach the transcript: {:#?}",
            outcome.transcript.messages
        );
        let calls = std::fs::read_to_string(count).map_or(0, |log| log.lines().count());
        (seen, outcome, calls)
    };

    // Breaking on the supervisor's *opening* stops before it is ever asked, so the
    // run costs nothing beyond the worker turn already paid for.
    let opening = scratch_path("observing-break-supervisor-opening");
    let (seen, outcome, calls) = run_until(
        |s| {
            matches!(
                s,
                Seen::Opened {
                    role: Role::User,
                    ..
                }
            )
        },
        &opening,
    );
    assert_eq!(seen.len(), 6, "{seen:#?}");
    assert!(matches!(
        seen[5],
        Seen::Opened {
            role: Role::User,
            ..
        }
    ));
    assert_eq!(calls, 0, "no supervisor process should have been spawned");
    let agent_only = outcome.usage.clone();
    assert_eq!(
        agent_only.as_ref().and_then(|u| u.output_tokens),
        Some(1),
        "only the agent turn is billed: {agent_only:?}"
    );

    // Breaking on the supervisor's own words stops after it answered — a distinct
    // outcome: the process ran and is billed, and the instruction is still dropped.
    let said = scratch_path("observing-break-supervisor-said");
    let (seen, outcome, calls) = run_until(
        |s| {
            matches!(
                s,
                Seen::Said {
                    role: Role::User,
                    ..
                }
            )
        },
        &said,
    );
    assert_eq!(seen.len(), 7, "{seen:#?}");
    assert!(matches!(
        seen[6],
        Seen::Said {
            role: Role::User,
            ..
        }
    ));
    assert_eq!(calls, 1, "exactly one supervisor process was asked");
    assert_eq!(
        outcome.usage.as_ref().and_then(|u| u.output_tokens),
        Some(2),
        "the agent turn plus the supervisor turn: {:?}",
        outcome.usage
    );

    // And breaking on its *close* — the last thing it is offered — behaves the
    // same, so allowing the words through is not what pushed them.
    let closed = scratch_path("observing-break-supervisor-closed");
    let (seen, outcome, calls) = run_until(
        |s| {
            matches!(
                s,
                Seen::Closed {
                    role: Role::User,
                    ..
                }
            )
        },
        &closed,
    );
    assert_eq!(seen.len(), 8, "{seen:#?}");
    assert!(matches!(
        seen[7],
        Seen::Closed {
            role: Role::User,
            ..
        }
    ));
    assert_eq!(calls, 1, "exactly one supervisor process was asked");
    assert_eq!(
        outcome.usage.as_ref().and_then(|u| u.output_tokens),
        Some(2)
    );
}

/// Write `path` and pin its modification time, so a newest-first listing has one
/// right answer rather than whatever order the writes happened to land in.
fn write_modified_at(path: &std::path::Path, modified: std::time::SystemTime) {
    std::fs::write(path, "plan\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

/// The files a judge-side prompt listed beneath `dir`, in order, and its omission
/// line when it had one.
fn listed_under(prompt: &str, dir: &std::path::Path) -> (Vec<String>, Option<String>) {
    let header = format!(
        "  - {} (directory; its files, newest-modified first):\n",
        dir.display()
    );
    let body = prompt
        .split_once(&header)
        .unwrap_or_else(|| panic!("no listing for {}: {prompt}", dir.display()))
        .1;
    let mut files = Vec::new();
    let mut omitted = None;
    for line in body.lines() {
        if let Some(file) = line.strip_prefix("    - ") {
            files.push(file.to_string());
        } else {
            omitted = line.strip_prefix("    ").map(str::to_string);
            break;
        }
    }
    (files, omitted)
}

#[test]
fn named_artifacts_reach_every_judge_side_prompt_and_are_reread_each_turn() {
    // The defect this closes: a judge whose only mediated evidence is `git_status`
    // / `git_diff` cannot see a product written under a gitignored path. The
    // worktree is a real repository whose `.gitignore` hides both artifacts, the
    // harness is the stand-in reached through ordinary oneharness config, and the
    // stand-in records every judge-side prompt it was handed.
    use std::time::{Duration, SystemTime};
    let dir = harness_project("artifact-evidence");
    let log = scratch_path("artifact-evidence-prompts.log");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    std::fs::write(dir.join(".gitignore"), "/design.md\n/.plans/\n").unwrap();
    std::fs::write(dir.join("design.md"), "the design\n").unwrap();
    let plans = dir.join(".plans");
    std::fs::create_dir_all(plans.join("nested")).unwrap();
    let base = SystemTime::now() - Duration::from_secs(3600);
    // 53 files: three over the bound, the newest one directory down.
    let seeded = |i: u64| {
        if i == 52 {
            plans.join("nested").join("plan-52.md")
        } else {
            plans.join(format!("plan-{i:02}.md"))
        }
    };
    for i in 0..53 {
        write_modified_at(&seeded(i), base + Duration::from_secs(i));
    }
    let status = git(&["status", "--porcelain=v1"]);
    assert!(
        !status.contains("design.md") && !status.contains(".plans"),
        "git_status's own command cannot see either artifact: {status}"
    );

    let design = dir.join("design.md");
    let provider = OneharnessProvider::new().with_judge_config(dir.join("oneharness.toml"));
    // The worker gives the same reply every turn; that must not settle the run
    // before the second supervisor turn this journey compares against the first.
    let engine = Engine::new(&provider, settings().with_settle_on_noop(false));
    let skill = Skill::new("demo", dir.to_str().unwrap(), "[[reply:wrote the plan]]");
    let task = format!(
        "write the plan [[artifact-evaluator:{}]][[artifact-supervisor-turns:2]]",
        log.display()
    );
    let user = SimulatedUser::new("a design reviewer")
        .done_when("the plan is written")
        .max_turns(3)
        // An absolute file, a relative directory, and a path that does not exist.
        .artifacts([
            design.display().to_string(),
            ".plans".into(),
            "absent.md".into(),
        ]);
    let fresh = plans.join("fresh.md");
    let outcome = engine
        .run_observing(
            &Conversation::multi_turn(skill, task, user),
            &mut |observation| {
                // Between the first supervisor turn and the second, the product grows.
                if let Observation::TurnOpened(opened) = observation {
                    if matches!(opened.role, Role::User) && opened.turn == 2 {
                        write_modified_at(&fresh, base + Duration::from_secs(1800));
                    }
                }
                ControlFlow::Continue(())
            },
        )
        .expect("a named path that does not exist never fails the run");
    assert_eq!(outcome.transcript.assistant_turns(), 2);

    // And again before the judgements scored against the finished transcript.
    let after_run = plans.join("after-run.md");
    write_modified_at(&after_run, base + Duration::from_secs(2400));
    assert_eq!(
        engine
            .judge_boolean("the plan is sound", &outcome.transcript)
            .unwrap()
            .value,
        JudgeValue::Bool(true)
    );
    assert_eq!(
        engine
            .judge_numeric("the plan is sound", 0.0, 10.0, &outcome.transcript)
            .unwrap()
            .value,
        JudgeValue::Number(10.0)
    );
    assert_eq!(
        engine
            .assess("assess the plan", &outcome.transcript)
            .unwrap()
            .text,
        "artifacts assessed"
    );

    let recorded = std::fs::read_to_string(&log).unwrap();
    let prompts: Vec<&str> = recorded
        .split("=== end of prompt ===")
        .filter(|prompt| prompt.contains(onejudge::EVIDENCE_PROMPT_MARKER))
        .collect();
    let kinds: Vec<&str> = prompts
        .iter()
        .map(|prompt| {
            if prompt.contains("completion supervisor") {
                "supervisor"
            } else if prompt.contains("Assessment request:") {
                "assessment"
            } else if prompt.contains("Score how well") {
                "numeric"
            } else {
                "boolean"
            }
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "supervisor",
            "supervisor",
            "boolean",
            "numeric",
            "assessment"
        ]
    );

    let seeded_newest_first: Vec<String> = (0..53)
        .rev()
        .map(|i| seeded(i).display().to_string())
        .collect();
    for (index, prompt) in prompts.iter().enumerate() {
        assert!(
            prompt.contains(
                "They may be untracked or gitignored, so `git_status` and `git_diff` do not \
                 show them: read them directly."
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(&format!("  - {}\n", design.display())),
            "{prompt}"
        );
        assert!(
            prompt.contains(&format!(
                "  - {} (does not exist)\n",
                dir.join("absent.md").display()
            )),
            "{prompt}"
        );
        // Each turn lists the directory as it is when that turn's prompt is built.
        let written_since: Vec<String> = match index {
            0 => vec![],
            1 => vec![fresh.display().to_string()],
            _ => vec![after_run.display().to_string(), fresh.display().to_string()],
        };
        let omitted = 3 + written_since.len();
        let expected: Vec<String> = written_since
            .into_iter()
            .chain(seeded_newest_first.iter().cloned())
            .take(50)
            .collect();
        let (files, omission) = listed_under(prompt, &plans);
        assert_eq!(files, expected, "prompt {index} ({})", kinds[index]);
        assert_eq!(
            omission,
            Some(format!(
                "({omitted} older files omitted; read the directory to see them)"
            )),
            "prompt {index} ({})",
            kinds[index]
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_command_judge_receives_resolved_artifacts_only_when_they_are_named() {
    // Protocol v7 over the real subprocess boundary: the echo double records the
    // judge request it was sent.
    let log = scratch_path("command-judge-artifacts.jsonl");
    let provider = echo();
    let engine = Engine::new(&provider, settings());
    let design = std::env::temp_dir().join("design.md").display().to_string();
    let criterion = format!("[[record:{}]]", log.display());
    for user in [
        SimulatedUser::new("a reviewer").artifacts([design.clone(), ".plans".into()]),
        SimulatedUser::new("a reviewer"),
    ] {
        let outcome = engine
            .run(&Conversation::multi_turn(
                skill_with("draft it"),
                "write the design",
                user.done_when("echo").max_turns(1),
            ))
            .unwrap();
        engine
            .judge_boolean(&criterion, &outcome.transcript)
            .unwrap();
    }
    let requests: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0]["evidence"]["artifacts"],
        serde_json::json!([
            design,
            std::path::Path::new("/skills/demo")
                .join(".plans")
                .display()
                .to_string()
        ])
    );
    assert_eq!(requests[1]["evidence"]["worktree"], "/skills/demo");
    assert!(
        requests[1]["evidence"].get("artifacts").is_none(),
        "{}",
        requests[1]
    );
}
