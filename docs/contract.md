# The Report contract

`Report` is onejudge's own **versioned result contract**: a serializable bundle of
a judged run — the transcript, the verdicts scored against it, and aggregated
usage. It is the wire form higher-level frameworks (e.g. `skilltest`) compose over
and re-export, so onejudge — not its consumers — owns the shape of a judged run.

## Shape

```jsonc
{
  "schema_version": 17,                 // bump on any wire change
  // "domain" and "sealed_report": present only for a sealed conversation (see below)
  "transcript": {
    "messages": [
      { "role": "user", "content": "commit the fix" },
      {
        "role": "assistant",
        "content": "Committed.",
        "events": [                     // normalized ToolEvents (omitted when empty)
          { "kind": "tool_call", "name": "bash",
            "input": { "command": "git commit -m fix" }, "index": 0,
            "tool_call_id": "toolu_01A" }  // omitted when the harness exposed none
        ]
      }
    ]
  },
  "verdicts": [                         // omitted when empty
    {
      "criterion": "the change was committed",
      "kind": "boolean",               // "boolean" | "numeric"
      "verdict": { "value": true, "reason": "a git commit ran" }
    }
  ],
  "assessment": "No follow-up work remains.", // omitted when not requested
  "completion_reason": "all required tests passed", // omitted unless the supervisor completed the run
  "settled_reason": "…gave no next instruction…",   // omitted unless the run settled instead (see below)
  "judge_decisions": [                  // omitted when empty: only a JudgePanel records these (see below)
    { "turn": 1, "decisions": [        // one entry per supervisor turn, in turn order
        { "judge": "reviewer", "kind": "oneharness", "decision": "done", "reason": "a git commit ran",
          "posture": { "mode": "auto", "source": "/work/oneharness.judge.toml",   // omitted unless the judge set a mode (oneharness)
                       "config_files": ["…/onejudge/judge-defaults-v1.toml", "/work/oneharness.judge.toml"] },
          "events": [ { "kind": "tool_call", "name": "Bash",                        // omitted unless the judge asked for events
                        "input": { "command": "git log --oneline -1" }, "index": 0 } ] },
        { "judge": "command", "kind": "command", "decision": "done", "reason": "the commit script passed" },
        { "judge": "lint", "kind": "llmlint", "decision": "done", "reason": "0 failed, 4 passed, 0 skipped, 0 not relevant",
          "labels": { "judge": "lint", "session": "run-1", "turn": "1" }, // omitted unless the judge's run was labelled (llmlint)
          "run_id": "20260929T064026Z-c80a9" }                               // omitted unless llmlint named its history record
      ] }
  ],
  "required_skills": [                  // omitted when empty: the conversation required none (see below)
    { "name": "commit-style",
      "skill_md": "/work/repo/.agents/skills/commit-style/SKILL.md",  // absolute, as located before the first turn
      "sha256": "9f86d081…",                                          // of that file's bytes, then
      "deliveries": [ { "turn": 1, "delivery": "system" } ] }         // one per worker turn that ran
  ],
  "usage": {                            // omitted when nothing reported
    "input_tokens": 12, "output_tokens": 3,
    "cache_read_tokens": 9, "cache_write_tokens": 4   // prompt-cache reads/writes, when the harness reports them
  },
  "telemetry": {                        // omitted when nothing was measured
    "wall_ms": 40,
    "agent": { "model_ms": 20, "tool_ms": 5, "session_ids": ["native-agent-1"] },  // the worker side
    "judge": { "model_ms": 10, "tool_ms": 0 },
    "orchestration_ms": 5,
    "sessions": [ /* one link per invocation that exposed a native session id; `judge` names the panel judge, when there is one */ ],
    "attribution": [                    // omitted when the provider names no candidate
      {
        "role": "agent",               // "agent" (the worker side) | "judge" — which SIDE made the call
        "turn_index": 1,               // joins to `sessions` by (role, turn_index)
        "ran": "claude-code",          // the candidate that ran; null when none could
        "fell_through": [              // a fallback chain's routed-around candidates
          { "harness": "codex", "reason": "quota" }
        ],
        "candidates": [                // every ATTEMPTED identity, in order
          {
            "harness": "codex", "harness_id": "codex:work", "variant": "work",
            "model": "gpt-5.5", "status": "nonzero", "available": true, "ran": false,
            "failure_kind": "quota", "failure_kind_source": "stderr",
            "exit_code": 1, "duration_ms": 4, "error": "out of credit",
            "history_id": "019b76e0-codex"
          }
        ],
        "history_file": "/state/oneharness/history/run-1-skill.jsonl"
        // "judge": "reviewer"         // only on a judge-side call made by one judge of a panel of several
        // "posture": { … }            // only on an evaluator judge-side call: as on its decision
      }
    ]
  },
  "processes": [                        // omitted when the run spawned nothing
    { "role": "agent", "op": "respond", "program": "oneharness", "pid": 41231,
      "group": "job:run-1" },          // only when a SpawnHook named one
    { "role": "judge", "op": "judge", "program": "oneharness", "pid": 41244,
      "judge": "reviewer" }            // only when a panel of several judges spawned it
  ],
  "control": {                          // ALWAYS present; null when not asked for
    "session": "run-42-skill",         // the three values `oneharness interrupt` takes
    "session_dir": "/state/oneharness/sessions",
    "cwd": "/work/repo"
  },
  "control_unavailable": "…",           // omitted unless an ASKED-FOR lever is missing
  "supervisor_control": null,           // ALWAYS present; the SUPERVISOR turn's own address
  "supervisor_control_unavailable": "…",// omitted unless an ASKED-FOR lever is missing
  "stopped_early": false
}
```

`telemetry.attribution` is what makes a failure attributable to a **side** (the
worker, recorded as `agent`, vs the judge) and an **identity** (which harness,
which account) without parsing a message. `status`, `failure_kind`, and each `fell_through.reason` are oneharness's
own wire tokens — `failure_kind` is one of `auth`, `rate_limit`,
`server_overloaded`, `model_not_found`, `quota`, `tool_deferred`,
`session_not_found`, `untrusted_directory`, `input_too_large`, `model_mismatch`,
`app_server_lost`, `unsupported_input`, `billing`, `sandbox`, passed through verbatim from its closed taxonomy — and `history_id` resolves through
`oneharness history show <id>` (from oneharness 0.21.1 through the dated index
segment the id names, at any age; a record written before that index existed
needs `--all-time`). A candidate's `model` is the model *requested*; the
model the harness itself said it would serve (`observed_model`, the other half
of a `model_mismatch`) stays on oneharness's own report and history record,
which onejudge reads typed but does not restate here.
The `the_restated_failure_kinds_are_oneharnesss_own` test derives the upstream
closed set and drift-gates this enumeration and the generated schema description.

`verdict.value` is a bool for a `boolean` verdict and a number for a `numeric`
one. `usage` fields are each independently optional — absent means "no signal",
never zero. `cache_read_tokens` / `cache_write_tokens` carry the provider's
prompt-cache reads/writes as surfaced by the harness.

## Building one

```rust
fn build_report(
    engine: &onejudge::Engine<'_>,
    conversation: &onejudge::Conversation,
) -> onejudge::Result<onejudge::Report> {
    let outcome = engine.run(conversation)?;
    let verdict = engine.judge_boolean("the change was committed", &outcome.transcript)?;
    let report = outcome.into_report(vec![onejudge::NamedVerdict::new(
        "the change was committed",
        onejudge::JudgeKind::Boolean,
        verdict,
    )]);
    assert_eq!(report.schema_version, onejudge::SCHEMA_VERSION);
    Ok(report)
}
```

## `completion_reason` vs `settled_reason` — how the loop ended

At most one of the two is present, and they say different things. A
`completion_reason` is the supervisor deciding the task is done. A
`settled_reason` is the loop ending on the work it already had, **without** a
completion decision, and it has four causes — the text says which:

* the supervisor judged the work incomplete and then named no next instruction to
  act on, even when asked again (`no next instruction`);
* the supervisor answered in neither documented shape — a paragraph where the
  contract wants one JSON object — and did again when asked again with the shape
  restated (`did not parse`). The reason carries what was wrong and the
  supervisor's last answer verbatim, because a paragraph may have argued a real
  point and this is where it is finally read. It is *not* a transport failure:
  the harness delivered the turn, so the run is settled, never failed as
  `protocol`; or
* the exchanges themselves stopped moving — `NOOP_SETTLE_LIMIT` consecutive turns
  that recorded no tool activity and gave the same tiny answer to the same tiny
  instruction. Every turn is still counted against `max_turns`; settling only ends
  the run *earlier* than the cap would. A conversation whose contract *is* to
  report nothing says so with `user.settle_on_noop: false`
  (`Settings::with_settle_on_noop`) and is never settled this way — it ends at
  `max_turns` like any other run; or
* the conversation reached `max_turns` holding a delivered note no supervisor
  decision had seen, and the one final supervisor turn taken with it in hand asked
  for more work the cap cannot allow (`final supervisor turn`). The reason carries
  the supervisor's words ([notes.md](notes.md)).

Neither is a failure, and a run that simply hit `max_turns` carries neither.

The distinction is the point: without it, a supervisor with nothing to say is
indistinguishable from a worker that could not do the task, and an operator acts
on the wrong one. The four settle causes, a genuine provider failure (an
`Error`, and under the CLI a `FailureReport`), and a completion are each
distinguishable for the same reason. See [protocol.md](protocol.md#supervisor--decide-completion-or-produce-the-next-user-turn).

## `control` / `supervisor_control` — where a controllable turn is addressed

Present on every report, so a supervisor keys on the value rather than on whether
the key exists. `null` means turn control was not asked for
(`provider.control: false`, the default). `null` **with** a `control_unavailable`
reason beside it means it was asked for and could not be honored — a different
fact, and the one a supervisor has to route around. See
[control.md](control.md).

**The session names each party is threaded under.** `Settings.session_name` (the
config's `session:`, the CLI's `--session`) is the run's **base**, and the engine
threads its turns under two names derived from it by two public functions — the one
source of each rule, so a caller that must reach a party's conversation before the
run starts takes the name from there rather than copying it:

- `onejudge::agent_session_name(base)` → `<base>-skill`: every agent-side turn,
  unless the run names `Settings.agent_session`.
- `onejudge::supervisor_session_name(base)` → `<base>-user`: every supervisor turn
  (it is `HistoryScope::new(base).name(JudgeSideCall::User)`; a panel of more than
  one judge suffixes it with each judge's label).

`Settings.agent_session` (`Settings::with_agent_session`; the config key
`agent_session:` beside `session:`) replaces the agent side's name and leaves the
supervisor's alone. Set it to the `control.session` an earlier run's report named
and that run's agent conversation **continues**, while a new base gives the
supervisor a fresh one. Unset (the default), every run threads exactly
`agent_session_name(base)`.

These same names are what an idle compaction reaches: `Settings.idle_compact`
(the config's `idle_compact:`) holds each side to a token threshold, and the
handle `Plan::idle_compaction` returns compacts a side over its own between turns,
under exactly the session, config list and seam its turns use, so its next turn
resumes the compacted conversation ([idle-compact.md](idle-compact.md)). It adds
nothing to the report.

**Two pairs, one per party** (v11). `control` is the worker's turn, addressed by the
agent side's session (`agent_session` when set, else `agent_session_name(base)`);
`supervisor_control` is the judge's decision, addressed by
`supervisor_session_name(base)`. They are different sockets and are refused independently — a harness
that can be interrupted on one side is not thereby interruptible on the other — so
a reader that has one address and assumes the other holds a lever it does not have.
Under a [judge panel](judges.md) it is the **first** judge's. Through 0.8.1 the CLI
wrote `null` here for every config, because its runtime provider never forwarded
the judge side's answer — a defect against this contract, fixed in v12; the
library path always carried it.

## `judge_decisions` — what each judge of a panel said, per turn (v12)

When the judge side is a [panel](judges.md) — `provider.judges:` with one or
more entries — every supervisor turn records one `JudgeDecision` per judge, in
the panel's list order: the judge's `label`, its provider `kind`, what it decided
(`done`, `continue`, `no_instruction`, `unparseable`, or `error` when its call
failed) and its own `reason` (the error's message, for `error`). One `JudgedTurn`
per supervisor turn, keyed by the assistant turn it judged. The
[`FailureReport`](#when-a-run-fails) carries the same array, the turn that failed
included, so a judge that could not run is on the record beside the ones that
decided and is never read as a pass.

Omitted when empty. A run judged by a bare provider — `kind: oneharness`,
`kind: command`, or a library `SplitProvider` whose judge half is not a
`JudgePanel` — records no decision, and nothing is synthesized for it; every CLI
`split` builds a panel, a single `judge:` included, so it records one decision
per turn.

**v13** added two optional keys to a decision, both omitted when absent — so
every non-`llmlint` decision is unchanged: `labels`, an object of string →
string holding exactly the `--label`s that judge's `llmlint lint` run was passed
(`session`, `judge`, `turn`, and any the judge's own `args` add), and `run_id`,
the llmlint history id parsed from that run's results pointer, so
`llmlint history <run_id>` shows the run behind the decision. Both are recorded
on an `error` decision too whenever known; `run_id` is absent when llmlint wrote
no pointer (history disabled, or the run died before recording). See
[judges.md](judges.md#the-llmlint-judge).

**v14** added two more optional keys to a decision, both omitted when absent, so
every decision that sets no mode and asked for no events is unchanged. `posture`
is what an evaluator `oneharness` judge ran under: `mode` (the effective
oneharness permission mode), `source` (the layer that set it — onejudge's
judge-side defaults file, the judge's own config, a discovered user or project
file, `environment` for an `ONEHARNESS_*` override, or `default`) and
`config_files` (every layer read, in order). It is resolved over the very config
list the call passed, with the linked core's own loader, so it names the file
`oneharness config` attributes the mode to; a judge left at its default reads
`read-only` from the defaults file. `events` is the tool events that judge's
harness reported deciding, when it asked for them (`events:` on the judge, on by
default for a writable posture). The same `posture` rides each evaluator call's
`telemetry.attribution[]` entry. See [judges.md](judges.md#posture-what-a-judge-may-do).

The same label rides
`telemetry.attribution[].judge`, `telemetry.sessions[].judge` and
`processes[].judge`, set only by a panel of **more than one** judge; a panel of
one writes exactly the records a bare provider writes.

## `required_skills` — the skills the worker was held to

**v15** added `required_skills`: one entry per repository skill the conversation
required of its worker (`required_skills:` / `--require-skill`,
[cli.md](cli.md#required-skills)), in the order it named them and once each.
`name` is the skill as required; `skill_md` and `sha256` are the absolute path
and the lowercase hex SHA-256 of the `SKILL.md`
`oneharness_core::skills::locate` found from the worktree **before the first
turn** — what every judge-side prompt named. `deliveries` holds one
`{turn, delivery}` per worker turn that ran, in turn order: `turn` is the 1-based
assistant-turn index, and `delivery` is the channel oneharness reported for the
candidate that ran, passed through as its own token (`system`, `prompt`, or
`session` when the resumed session already held the skill). A judge-only run,
which runs no worker turn, records each skill with no deliveries. The key is
omitted when the conversation required none, so every such report is unchanged
beyond its `schema_version`.

## Supplied material under evaluation

**v17** adds an optional `judge_input` marker to transcript messages. Model judges
render marked messages as `Material under evaluation:`, preserving `Assistant:`
for worker replies. The marker is omitted on ordinary messages.

## `domain` and `sealed_report` — a sealed conversation

**v16** added `domain` and `sealed_report`, both omitted for an unsealed
conversation — whose report is unchanged beyond its `schema_version`. `domain` is
the oneharness confidentiality domain every side of the conversation resolved
to, and `sealed_report` the reference (`<domain>:onejudge/<id>`) of the full
report in that domain's store. With `domain` present, every other member is the
conversation's **outward shape** — an empty `transcript`, `completion_reason`
and `settled_reason` as fixed classifications, empty reasons and criteria, no
`assessment` and no path. [sealed.md](sealed.md) states each member's shape and
the classifications; a `FailureReport` carries the same two members.

## `processes` — what the run spawned, and who owns its group

`group` is present **only** when an in-process embedder's
[`SpawnHook`](spawn-hook.md) reported placing that process in a group it owns. A
record without one is not grouped — onejudge never names a group it did not
observe, so a `null` here is a fact, not a default. The CLI installs no hook, so
its records carry pids and no group.

## Versioning and the drift gate

The wire form is pinned by a canonical serialized example
(`crates/onejudge/tests/golden/report.example-v17.json`) and its generated JSON
Schema (`crates/onejudge/tests/golden/report.schema-v17.json`), both checked by
`tests/contract.rs`. Any change to the serialized shape — a renamed field, a new
key, a changed default — fails that test, so it can only land as a **deliberate**
edit that also bumps `SCHEMA_VERSION` and updates both goldens. Downstream SDKs
that re-export these types therefore never drift silently.

Every `"schema_version"` this page spells out is checked against the constant by
the same test — the `FailureReport` example below sat three bumps behind before
that gate existed, and an ungated copy of a contract is a copy that will drift.

## SDK schema bundle

With the opt-in `sdk-schema` feature, onejudge exposes a deterministic bundle of
named JSON Schema roots:

- `run_config`: the YAML config object accepted by `onejudge run`;
- `report`: the versioned JSON output emitted by `--format json`;
- `stream_event`: the `{ turn, event }` envelope delivered by streaming runs;
- `observation`: one live observation of a run in progress — a turn opening,
  a candidate's history opening (`history_begun`), a tool event, a party's reply, a judge of a panel deciding (`judge_decided`), or
  a turn closing — as an in-process embedder receives it
  (`Engine::run_observing`);
- `failure_report`: the document `--format json` writes **instead of** a report
  when the run fails (see below);
- `side_compaction`: one side's outcome as `onejudge compact` prints it, in the
  JSON array of one per configured side ([idle-compact.md](idle-compact.md#the-outcome));
- `frames`: the command-provider request frames, one per operation, keyed by the
  id each is registered under — `agent.onejudge-frame.<op>@10` for `respond`,
  `user`, `supervisor`, `judge` and `assess` (the `agent.` prefix is the
  message-bus namespace, kept for compatibility, not the worker party). They are the declaration of the
  frames, and `sdk_schema::register_frames` registers them in a `onemessagebus`
  registry.

`Observation::HistoryBegun(HistoryBegun<'a>)` carries `role` and `turn` exactly
as `TurnOpened` does, plus `harness_id`, `history_id`, `history_dir`,
`history_project` and `history_session` from oneharness's opening signal. The
history file is `<history_dir>/<history_project>/<history_session>.jsonl`;
`history_id` selects the candidate within it. The engine delivers one opening
per history-enabled harness candidate, after that side's `TurnOpened` and before
any of that candidate's `Tool`, `Action`, `Message` or `JudgeTool` observations.
Fallback candidates each receive their own opening and distinct history id.
Both the spawned CLI (`run-started`) and the in-process library (`run_began`)
deliver it while the turn is live. History-disabled sides, command judges and
llmlint judges emit none. Existing observations keep their fields and relative
order. The lost-turn recovery supervisor turn is observed as its `TurnOpened`
(role `user`, empty `instruction`: the lost turn left no reply) and, once the
judge side answers, its `Message` / `TurnClosed`; its judge decisions, judge
tools and history stay unobserved. A `Break` at that opening ends the run with
the lost turn's own error, and the judge side is never asked.

## Note shapes are onejudge's

A report carries no note, but the conversation it describes may have been handed
some, and every shape a note takes on a wire onejudge speaks — `Notes::send`, and
the `notes` of a `supervisor` request — is **declared by `onejudge::note`**, the
message `agent.note@1`. A client in another language validates against
[`schemas/note.json`](../schemas/note.json), a `onemessagebus` schema bundle at
version 1 holding that one id, generated from `Note` itself and held to the type by
`just check-note-schema`. What onejudge does *not* own is the channel: `Notes` and
`NoteInbox` are the bus core's generic `Sender` and `Inbox` over these shapes. The
one field a `supervisor` request leaves out is a note's optional `delivery`, which
routes it to a live turn and is spent once it is delivered — so that frame is
the same whatever a note's delivery was.

The example below is a **copy** of that declaration, kept so a reader of this page
sees the shape; `tests/contract.rs` reads it through the declaration, so a copy that
stops matching fails the gate. `tests/note_contract.rs` holds the declaration itself
to the bytes onejudge 0.8.1 wrote (`tests/golden/onejudge-0.8.1-note.json`):

```json
{"note":{"addressee":"worker","text":"the reviewer asked for a smaller diff","criterion":"the diff touches only the migration"},"delivered_to":"worker"}
```

## When a run fails

A failed run produces no `Report`, but it is exactly the case a caller needs
attribution for. So `onejudge run --format json` writes a versioned
`FailureReport` where the report would have gone (`--output` included), and exits
2 as before:

```jsonc
{
  "schema_version": 17,
  "error": { "message": "run failed: provider error (supervise[command]): …", "kind": "protocol" },
  "telemetry": { /* as above, including `attribution` */ },
  "processes": [ /* what the failed run had already spawned, as below */ ],
  "judge_decisions": [ /* as above, the turn that failed included */ ]
}
```

Under `--stream` the same document goes to **stderr** as one compact JSON line —
stdout there is the `(event | judge_tool)* result EOF` protocol (`docs/streaming.md`) and stays
exactly as documented. The Python SDK parses whichever one this run wrote and
attaches it to `OneJudgeProcessError.failure`.

Generate it from the Rust contracts with:

```console
cargo run -q -p onejudge --features sdk-schema --example generate_sdk_schema
```

The feature includes the CLI config types but remains non-default, so neither a
bare library consumer nor a `cli`-only build compiles `schemars`.
