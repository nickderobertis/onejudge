# The CommandProvider JSON-lines protocol

`CommandProvider` speaks a small, stable protocol so any command — a custom
backend, or the deterministic test doubles — can act as a `Provider`. It is a
one-shot exchange per operation: onejudge spawns the command, writes **one JSON
request object** and a newline to the child's stdin, closes stdin, and reads
**one JSON response object** from stdout. A non-zero exit, empty stdout, or
unparseable/wrong-shaped output is a loud error (a classified
`ProviderErrorKind::Protocol` / `Spawn`), never a silent empty turn.

All five operations are distinguished by the request's `op` field.

This is not the only provider protocol: an `oneharness`-kind provider can instead
publish its worker turn incrementally, as NDJSON tool events followed by a terminal
report line. See [streaming.md](streaming.md). The two are independent — a
`CommandProvider` exchange is unchanged by it.

## Protocol version

**v10** (current) — adds the optional `judge_input` marker to transcript
messages: supplied material is rendered as `Material under evaluation:` rather
than `Assistant:`. Ordinary messages omit the marker.

**v9** — adds `required_skills` to every judge-side request: the
`supervisor` and `assess` requests carry it as a member of their own, a `judge`
request inside its `evidence` (see [Required skills](#required-skills-v9)). It
is omitted when the conversation required none, so a v8 command sees a
byte-identical request and needs no change. **v8** added the required `turn`
outcome to every `supervisor` request. **v7** added `artifacts` to a `judge` request's `evidence`: the files
and directories the caller named for the evaluator to read directly (the
simulated user's `artifacts`, `user.artifacts` on the CLI), each resolved against
the worktree. They may be untracked or gitignored, which `git_status` and
`git_diff` cannot show. The member is omitted when none are named, so a v6
command sees a byte-identical request and needs no change.
**v6** additively permits an optional `evidence` member on `judge`
requests. It carries the producer-supplied worktree and exact absolute history
artifact paths; it is omitted when neither is available, and older providers may
ignore it. The response object is unchanged. **v5** added `notes` to the `supervisor` request: the role-addressed
corrections delivered into the run so far (see [notes.md](notes.md)). The field is
omitted when nothing has been delivered, so a v4 command sees a byte-identical
request and needs no change. **v4** added the unified `supervisor` operation. **v3** added the
`assess` free-text judgement operation. **v2**
dropped `platform` and `model` from every request: harness and
model **selection** is the command's own concern now (onejudge no longer passes
it). v1 carried `platform`/`model` on `respond` and `model` on `user`/`judge`.

## Schemas

**The schemas are the declaration of the request frames**; the prose and examples
below describe them. Each frame is registered as `agent.onejudge-frame.<op>@10` —
the version is the protocol version — generated from the type `CommandProvider`
writes it with:

| op | schema id |
| --- | --- |
| `respond` | `agent.onejudge-frame.respond@10` |
| `user` | `agent.onejudge-frame.user@10` |
| `supervisor` | `agent.onejudge-frame.supervisor@10` |
| `judge` | `agent.onejudge-frame.judge@10` |
| `assess` | `agent.onejudge-frame.assess@10` |

The `agent.` prefix of each id is the message-bus namespace, kept for
compatibility; it does not name the worker party, and frames for every party
carry it.

`onejudge::sdk_schema::frame_schemas()` answers them, `register_frames` registers
them in a `onemessagebus` registry, and the SDK schema bundle carries them under
`frames`. The committed schema-link bundle is
`schemas/judge-seat-frames.json`. Releases publish it at
`https://raw.githubusercontent.com/nickderobertis/onejudge/v<release>/schemas/judge-seat-frames.json@<protocol>`;
for v10, consumers pin the URL with `@10`.

## `respond` — run one skill turn

Request:

```json
{
  "op": "respond",
  "skill": { "name": "greeter", "path": "/skills/greeter", "instructions": "..." },
  "messages": [ { "role": "user", "content": "hi" } ],
  "session": "run-42-skill"
}
```

- `session` is the caller-owned name the engine threads across turns; the engine
  always sends it, so omit it from the request only when it is `None` (a stateless
  provider ignores it and reads the inlined `messages`).
- `messages` is the transcript so far; each message is `{role, content, events?}`
  where `role` is `user` / `assistant` / `system`.

Response:

```json
{
  "message": "Hello! How can I help?",
  "done": false,
  "usage": { "input_tokens": 12, "output_tokens": 8, "cache_read_tokens": 4, "cache_write_tokens": 0, "cost_usd": 0.0 },
  "events": [
    { "kind": "tool_call", "name": "bash", "input": { "command": "ls" }, "index": 0 }
  ]
}
```

- `message` (required) is the assistant reply.
- `done` (default `false`) signals the skill considers the task complete.
- `usage` (optional) — any subset of `input_tokens`, `output_tokens`,
  `cache_read_tokens`, `cache_write_tokens`, `cost_usd`; omit what you can't report
  (`null`/absent means "no signal", never zero).
- `events` (optional) — the normalized tool events the skill took this turn;
  each is `{kind, name?, input?, output?, index}`. They are attached to the
  assistant turn so the judge and `ToolQuery` can reason over them.

## `user` — produce one simulated-user turn

This operation remains for API compatibility and explicit role-play calls. The
engine's per-turn loop uses `supervisor` below.

Request:

```json
{ "op": "user", "persona": "A hurried shopper.", "messages": [ ... ], "session": "run-42-user" }
```

Response:

```json
{ "message": "And can I get it by Friday?", "stop": false, "usage": { ... } }
```

- `stop` (default `false`) ends the conversation.

## `supervisor` — decide completion or produce the next user turn

The engine sends exactly one request after each ordinary nonterminal worker turn:

```json
{"op":"supervisor","task":"fix it","persona":"A strict reviewer.","done_when":"tests pass","worktree":"/repo","history_name":"run-42-skill","turn":{"outcome":"taken"},"messages":[...],"session":"run-42-user"}
```

`session` is the judge's caller-owned session name — the bare `<base>-user`, or
`<base>-user-<label>` when this command is one judge of a
[panel](judges.md) of several, so each judge keeps its own state. `done_when`
is the criterion **actually in force**: the configured one plus every
criterion a delivered binding note added, composed by onejudge. `notes` (v5,
omitted when empty) carries what each party was told, so a command that renders its
own judge prompt can frame them by the role they address rather than reading them
as instructions to itself:

```json
{"op":"supervisor","...":"...","notes":[{"note":{"addressee":"worker","text":"the reviewer asked for a smaller diff","criterion":"the diff touches only the migration"},"delivered_to":"worker"}]}
```

`addressee` is who the note is *for* (`worker` / `supervisor` / `both`);
`delivered_to` is which party was handed it, and the two differ whenever a note
reached whichever party happened to be live. A note's `delivery` — whether it may
interrupt a live turn — is never written here: it is spent once the note has been
delivered, so the frame is the same whatever a note's delivery was. See
[notes.md](notes.md).

`turn` reports the classified outcome of the worker invocation this decision
follows. A successful invocation is taken even when its reply text is empty:

```json
{"turn":{"outcome":"taken"}}
{"turn":{"outcome":"lost","cause":"quota","harness":"codex:alternate"}}
```

For `lost`, `cause` is the candidate's `failure_kind`, otherwise its `status`,
of the invocation that lost turn recorded, or—when it recorded none, as a run
torn down before it reported—the classified provider-error token; an earlier
turn's candidate is never reported for it. It is non-empty,
one line, and at most 80 characters. `harness` is the composed id of the
candidate that ran, otherwise the last attempted candidate, and is omitted only
when no candidate was attempted.

When a turn is lost, onejudge asks the command supervisor exactly once using the
transcript as it stood before that turn. A non-zero command exit preserves the
lost turn's classified failure. A continue answer opens the next worker turn
with its `message` and counts toward the turn cap; a completion answer completes
the run with its `reason`. Model-backed and all other non-command supervisors
are not asked about a lost turn, spend no supervisor turn, and the run fails with
the original classified error. Nor is any supervisor asked about a turn that was
stopped rather than lost: one whose run's observer answers the recovery turn's
opening with a stop (a member being stopped tears its harness down, and the turn
that fails of it is the stop's doing, whatever its kind). A `cancelled` turn whose
observer does not stop is lost like any other, with its own cause and harness. A panel receives this exchange only when every
judge is a command provider.

Return exactly one discriminated shape. Completed requires a non-empty reason and
forbids `message`; continue requires the exact non-empty next user message:

```json
{"completion":true,"reason":"all required tests passed","usage":{...}}
{"completion":false,"message":"Run the integration suite too.","reason":"unit tests alone are insufficient","usage":{...}}
```

`message` reaches the worker **verbatim** as its next user turn and is the only
thing it receives, so `completion:false` obliges you to name a concrete, actionable
next instruction. A continue with an absent or blank `message` is not a protocol
error — onejudge repeats the identical request up to `SUPERVISOR_REASK_LIMIT`
times, and if the answer is still unusable the run *settles* on the work it has
(`settled_reason` in the report, see [contract.md](contract.md)) rather than
failing. A `message` that is *present* but keeps asking for nothing settles the run
too: `NOOP_SETTLE_LIMIT` consecutive exchanges that record no tool activity and
return the same tiny answer to the same tiny instruction end the loop on the work
it has, rather than re-prompting a finished task to the turn cap. What onejudge
never does is hand the worker an empty user turn. A malformed
response — not one JSON object, a missing `completion`, or a `completed` one
without a `reason` or carrying a `message` — is still a hard protocol error *on
this seam*: the party answering here is a program speaking this protocol, and a
program that breaks it is broken. A *model* answering through the oneharness seam
is held to the same two shapes but re-asked when it misses them, because the
turn was delivered and only its shape was wrong ([contract.md](contract.md)).

The transcript carries compact normalized event summaries, not raw tool dumps.
`worktree` and `history_name` let a backend inspect the full oneharness recording
when needed with `oneharness history show <history_name> --project <worktree>
--format text` (from oneharness 0.21.1 it reads the last 7 UTC days by default;
`--since <YYYY-MM-DD>` or `--all-time` reaches an older run).

## `assess` — write a free-text judgement

Request:

```json
{"op":"assess","prompt":"Identify useful follow-up work.","messages":[...]}
```

Response text must be non-empty; usage is optional:

```json
{"text":"Add a regression test for the discovered edge case.","usage":{"input_tokens":120,"output_tokens":12}}
```

## `judge` — score a criterion against the transcript

Request:

```json
{ "op": "judge", "kind": "boolean", "criterion": "the reply was polite", "messages": [ ... ], "evidence": { "worktree": "/repo", "history_files": ["/state/history/agent.jsonl"] } }
```

(`agent.jsonl` there is the worker side's history file.)

- `kind` is `boolean` or `numeric`; a numeric query also carries `min` and `max`.
- `evidence` is omitted without context. Its paths are producer-supplied artifact
  handles, never reconstructed from oneharness storage layout.
- `evidence.artifacts` (v7) lists the caller-named artifacts, already resolved,
  and is omitted when none are named:

```json
{ "op": "judge", "kind": "boolean", "criterion": "the design is sound", "messages": [], "evidence": { "worktree": "/repo", "history_files": [], "artifacts": ["/repo/.plans/design.md", "/repo/.plans"] } }
```

Response:

```json
{ "value": true, "reason": "the assistant used courteous phrasing", "usage": { ... } }
```

- `value` is a boolean for a `boolean` query and a number for a `numeric` one;
  onejudge type-checks it against the requested `kind`.
- `reason` (optional) is the one-sentence justification.

## Required skills (v9)

When the conversation names `required_skills` ([cli.md](cli.md#required-skills)),
every judge-side request tells the command which repository skills the worker
was required to use — the same facts an `oneharness` judge reads in its prompt's
`REQUIRED SKILLS` section. `supervisor` and `assess` carry the member at the top
of the request; `judge` carries it as `evidence.required_skills`:

```json
{"op":"assess","prompt":"Identify useful follow-up work.","messages":[],"required_skills":{"instruction":"The worker was required to use each repository skill below for this work, and oneharness delivered each one into the worker's context. Read each `SKILL.md` before ruling, and hold the worker to its instructions wherever they apply to the work it did.","skills":[{"name":"run-e2e","skill_md":"/repo/.agents/skills/run-e2e/SKILL.md","sha256":"9f2c…","deliveries":[{"turn":1,"delivery":"system"},{"turn":2,"delivery":"session"}]}]}}
```

- `instruction` is what the judge is asked to do with the list: read each
  `SKILL.md` before ruling and hold the worker to it.
- `skills[]` names each skill, the absolute path of the `SKILL.md` it resolved
  to, that file's `sha256`, and `deliveries` — how oneharness reported
  delivering it on each worker turn so far (empty before any worker turn, as in a
  judge-only run).
- The criterion the request already carries (`done_when`, or a `judge`
  request's `criterion` for the completion judgment) includes the clause that
  the worker followed each required skill, composed by onejudge.
- The member is omitted when no skill is required.
