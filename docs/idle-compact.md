# Compacting an idle conversation

A long-lived conversation grows with every turn on both of its sides — the agent
(worker) and each supervisor or judge — and every later turn pays for the whole
context in quota and latency. A harness's own autocompaction fires *inside* a turn
somebody may be waiting on. Many conversations sit idle for most of their life
between turns; compacting a side then, once it is large, costs no turn anything.

onejudge gives either side that compaction, held to a per-side token threshold that
is onejudge configuration.

## The setting

`Settings::idle_compact` (`Settings::with_idle_compact`), the config file's
`idle_compact:` key:

```yaml
idle_compact:
  agent_above_tokens: 200000        # the agent side, above this many tokens
  supervisor_above_tokens: 200000   # each harness-backed supervisor/judge side
```

Each key is optional and a positive token count; a zero or an unknown key is
refused when the config is read, naming the key. Absent — the default — compacts
nothing, and a run with no `idle_compact` behaves exactly as one before the key
existed. The type is `onejudge::IdleCompact`, whose thresholds are `NonZeroU64`,
so a zero cannot be built in the library either.

## Who triggers it

**onejudge triggers nothing by itself.** Its loop has no idle point: each turn opens
as soon as the one before it closes. The setting is read by a handle a host calls
when *it* knows the conversation is idle:

- **An embedder driving a `Plan`** takes `plan.idle_compaction()` — an
  `IdleCompaction`, `Clone + Send + Sync + 'static` and owning everything it needs —
  and calls `run(&cancel)` from its observation sink, between a supervisor's
  `TurnClosed` and the next worker turn. It can hand the handle to another thread
  while the engine waits in the sink.
- **A command-line user** runs `onejudge compact` between two `onejudge run`
  invocations of a conversation continued under one `session` (see
  [cli.md](cli.md#compacting-an-idle-conversation)).
- **A Python host** awaits `OneJudge.compact(config)`, which runs that verb and
  returns each side's outcome validated against the generated `side_compaction`
  schema (`python/onejudge-sdk/README.md`).

**Call `run` only while no turn is open on the conversation.** A compaction forks
the conversation and rebinds its session name to the fork; a turn in flight would
still be writing to the original.

`is_configured()` says whether any side has a threshold; with none, `run` invokes
nothing at all.

## Which conversation each side is

Each side is compacted through exactly the `oneharness` seam, config list, working
directory and session name its turns run under, read from the same places those
turns read them — never a copy of the rule:

| side | session | config list |
| --- | --- | --- |
| agent | `Settings::agent_session` when set, else `agent_session_name(session)` | the worker's: `worker_config`, or discovery — with onejudge's history default beneath it |
| supervisor, bare `oneharness` provider | `supervisor_session_name(session)` | the evaluator list its decisions run under: onejudge's judge defaults under its `judge_config`, or discovery — history beneath |
| supervisor, each `oneharness` judge of a `split` | the session the panel hands it: `supervisor_session_name(session)`, suffixed `-<label>` in a panel of more than one | that judge's own evaluator list |

The working directory is the skill's — where both sides' turns run. A side on a
`command` or `llmlint` provider keeps no oneharness session: it is reported
`skipped` with a reason, never an error. So is the supervisor side of a
conversation with no simulated user.

## What one side does

1. Read its size with `oneharness session context`. A refusal, an unreadable
   answer or a `not-resumable` conversation is `unread`, with the reason quoted. A
   resumable conversation whose size is unknown is `unknown-size`, and is never
   compacted blind. A size **at or under** the threshold is `under-threshold`.
2. Over the threshold, run `oneharness compact` with the same session, config list
   and working directory. oneharness compacts a **fork** and rebinds the session
   name to it only once the compaction completed (`compacted`), so the side's next
   turn — which resumes through its session name, as every turn does — continues
   the compacted fork. Any other end is `failed` (with the reason quoted) or
   `cancelled`, and leaves the original conversation exactly as it was.

Both verbs go through the seam that side's turns use: in process, the linked core's
`io::context::session_context` and `io::compact::compact_session`; where the
provider spawns `oneharness` (a `bin` is named, or a spawn hook is installed),
`<bin> session context` and `<bin> compact`, each process offered to the plan's
[spawn hook](spawn-hook.md) as `session-context` / `compact`.

A side run through a named `oneharness` binary needs **oneharness 0.32.6+**: the
first release whose CLI has `session context` (added in
[0.32.6](https://github.com/nickderobertis/oneharness/releases/tag/v0.32.6))
alongside `compact` (added in
[0.27.0](https://github.com/nickderobertis/oneharness/releases/tag/v0.27.0)), both
answering the JSON onejudge parses. An older binary has
no `session context`, so every side it runs reports `unread`.

A set `cancel` ends the verb in flight — through oneharness's cancel token in
process, through the same termination a spawned turn gets otherwise — and that
side reports `cancelled`; every side not yet started reports `cancelled` with a
reason saying so. `run` never returns an error and never panics on a harness's
behaviour.

A **sealed** plan's handle is not configured and invokes nothing
([sealed.md](sealed.md#what-a-sealed-conversation-does-not-do)).

## The outcome

`run` returns one `SideCompaction` per configured side, in order: the agent side,
then the supervisor side(s) in panel list order.

| field | meaning |
| --- | --- |
| `side` | `agent` or `supervisor` |
| `judge` | the judge's label, for a supervisor side in a panel of more than one |
| `session` | the oneharness session name compacted; `null` only when `skipped` |
| `threshold` | the threshold the side was held to; `null` when `skipped` |
| `status` | `compacted`, `under-threshold`, `unknown-size`, `unread`, `failed`, `cancelled` or `skipped` |
| `context_tokens` | the size `session context` read, when one was read |
| `context_tokens_after` | the compaction's after-count, when it completed and reported one |
| `reason` | why, for every status except `compacted` and `under-threshold` |
