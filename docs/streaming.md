# The streamed protocol

A onejudge turn can take 600–2000 seconds. Buffered, none of that is visible until
it ends: a supervising process cannot tell a working worker from a dead one, and a
UI has nothing to render. The streamed protocol makes the turn's tool activity a
first-class, incremental signal — **inbound** from a provider that publishes it,
and **outbound** from onejudge to its SDK consumers.

Both directions share these NDJSON envelopes, one JSON object per line:

```jsonl
{"type":"event", …}
{"type":"event", …}
{"type":"result", "report":{…}}
```

The inbound grammar is `(run-started | codex-reindex | event)* result EOF`: a
history-enabled candidate announces its address before its events, and a
`codex-reindex` line, which says Codex is slow to start because it is rebuilding
its thread index, is read and passed over. The outward grammar is
`(event | judge_tool)* result EOF`; history openings are delivered through the
library's observations, while outward `judge_tool` lines describe judge activity.

`event` lines carry live activity; the single `result` line ends the exchange and
carries the same document a buffered run produces. Every line names its own type,
so a consumer never has to guess a line's meaning from its position — but the
`result` line really is terminal, and **anything after it is a violation**.

## Inbound: a streamed provider

Set `provider.stream: true` under `kind: oneharness` (or
[`OneharnessProvider::with_streaming`] in Rust). The worker-side call then adds
`RunRequest::stream`, and onejudge receives each event on its `EventSink` as
oneharness observes it (on the spawning seam, `oneharness run --stream`, whose
stdout onejudge reads line by line)
instead of as one document.

```yaml
provider:
  kind: oneharness
  bin: ./scripts/oneharness-agent.sh   # any binary that speaks the protocol
  stream: true
```

| line | shape | meaning |
|------|-------|---------|
| event | `{"type":"event","event":{"kind":…,"name":…,"input":…,"index":…}}` | one normalized tool event, published the instant it is observed |
| result | `{"type":"result","report":{…}}` | the terminal line; `report` is the `oneharness run` JSON report, parsed exactly as a bare report is |

The `event` object is a [`ToolEvent`](contract.md) — the same normalized shape the
buffered report's `events` array carries. onejudge delivers each one to the caller
immediately; the finished turn's events still come from the terminal report, so a
streamed turn and a buffered one produce an identical transcript.

**What is not the protocol is a loud error.** A provider that declared streaming
and then writes a line onejudge cannot model fails the run with a classified
`ProviderErrorKind::Protocol` error naming the line — never a swallowed event or a
vacuously empty turn:

- a line that is not valid JSON, or is JSON but not an object;
- a `type` other than `run-started` / `codex-reindex` / `event` / `result`, or a non-string `type`;
- an `event` line with no `event` object, or one that is not a tool event;
- a `result` line with no `report` object;
- a stream that ends before its `result` line;
- **any content after the `result` line** — a further event, a second result, or an
  envelope type this build does not model. onejudge reads on to EOF rather than
  stopping at the terminal line, so the trailing bytes are checked, not swallowed;
  a run that overran its own protocol must not look clean. (Trailing blank lines
  are fine — that is just how a writer ends its output.)

**One deliberate tolerance:** a line with *no* `type` at all is taken as the bare
report a run writes when it did not stream. That is what makes `stream: true` safe
for a wrapper that streams only when the underlying harness can — a degraded run
answers with one buffered document and is not a failed run. It is terminal on the
same terms: nothing may follow it either.

A provider that never streams needs no changes at all: leave `stream` unset and
onejudge parses one report document, exactly as before. Streaming is only ever
configured for the worker side. When an embedder uses `Engine::run_observing`,
onejudge also streams the harness invocations internally on both sides to learn
history addresses at their start. `Observation::HistoryBegun` carries the side's
`role` and `turn`, and oneharness's `harness_id`, `history_id`, `history_dir`,
`history_project` and `history_session`. It follows `TurnOpened` and precedes
that candidate's tool, action and message observations, once per candidate,
including fallback candidates. A side with history disabled emits none, as do
command and llmlint judges. These openings do not add lines to the outward
`onejudge run --stream` protocol.

A history-enabled spawned candidate first writes a `run-started` envelope with
`harness_id`, `history_id`, `history_dir`, `history_project` and `history_session`.
`HistoryBegun` requires a oneharness CLI at or above the
[advertised floor](oneharness-library.md).
The reader validates the opening with oneharness's typed stream grammar and delivers it
before reading the candidate's events. A stream from an older CLI without this
opening remains accepted; no history opening is invented from its final report.

## Outbound: `onejudge run --stream`

`onejudge run --format json --stream` republishes the run on **stdout** in the same
two envelopes, plus a third for what a judge did while deciding, so an SDK can
watch it live — the grammar is `(event | judge_tool)* result EOF`:

```console
$ onejudge run onejudge.yaml --format json --stream
{"type":"event","turn":1,"event":{"kind":"tool_call","name":"bash","input":{"command":"git commit -m fix"},"index":0}}
{"type":"judge_tool","turn":1,"judge":"reviewer","event":{"kind":"tool_call","name":"Bash","input":{"command":"cargo test"},"index":0}}
{"type":"result","report":{"schema_version":17,…}}
```

A `judge_tool` line is `Observation::JudgeTool` serialized: the turn the
supervisor decision belongs to, the judge's label (a bare provider's own,
`oneharness`) and the same `event` payload an `event` line carries. Only a judge
that asked for events writes one — `events:` on the judge, on by default when its
posture can change the tree ([judges.md](judges.md#posture-what-a-judge-may-do))
— so a run whose judges are all read-only writes exactly the two envelopes it
always did. A judge's events arrive when its decision does (a judge-side call is
buffered), before that decision's `result`.

The outbound `event` line adds `turn` — the 1-based assistant-turn index within the
run, which the provider upstream has no notion of. `report` is byte-for-byte the
versioned [`Report`](contract.md) a buffered `--format json` run prints, so a
consumer parses one contract either way, and the exit code is unchanged (`0`
completed and every boolean eval passed, `1` otherwise, `2` a bad config or a
provider failure). What each judge of a [panel](judges.md) decided reaches a
consumer there too, on the report's `judge_decisions`: the protocol itself is
unchanged by a panel.

Each line is flushed as it is written. Under `--format json`, `--stream` refuses
`--output` — the stream *is* stdout — and that misuse is a loud config error
(exit 2) rather than a silently discarded stream. `--format text --stream` is
accepted and means what `--format text` already does: the run drawn live.

A run that **fails** publishes no terminal line (there is no report), and stdout
keeps exactly this grammar: no third envelope type was invented for it. The
structured failure — the classified error plus the harness attribution
([contract.md](contract.md#when-a-run-fails)) — is written to **stderr** as one
compact JSON line, which the Python SDK parses onto
`OneJudgeProcessError.failure`.

Outbound streaming does **not** require an inbound streamed provider. A buffered
provider satisfies the same interface by replaying its finished turn's events, so
`--stream` always produces well-formed output; only *when* the events arrive
differs.

A **sealed** run's `event` and `judge_tool` lines carry `kind` and `index` and
nothing else, and its `result` line the sealed report ([sealed.md](sealed.md)).

## Consuming it

**Rust** — `Engine::run_streaming` (or `cli::run_plan_streaming`) takes a sink that
receives each `StreamEvent` as it arrives. Returning `ControlFlow::Break`
short-circuits: onejudge tears down the in-flight turn and the outcome reports
`stopped_early`.

```rust
use onejudge::{Conversation, Engine, OneharnessProvider, Settings, Skill};
use std::ops::ControlFlow;

let provider = OneharnessProvider::new().with_streaming(true);
let engine = Engine::new(&provider, Settings::new());
let conversation = Conversation::single_turn(Skill::new("agent", ".", "Do the work."), "go");
let outcome = engine.run_streaming(&conversation, &mut |event| {
    println!("turn {}: {}", event.turn, event.event.summary());
    ControlFlow::Continue(())
})?;
```

**Python** — pass `on_event` to `OneJudge.run`. The SDK adds `--stream`, reads the
NDJSON as it arrives, validates each line against the generated contract, and calls
back per event; the terminal report becomes the ordinary `RunResult`. Pass
`on_judge_tool` to be called back per `judge_tool` line the same way (either
handler streams the run); a line neither handler wants is still validated.

```python
from onejudge_sdk import OneJudge, StreamEvent

def watch(event: StreamEvent) -> None:
    print(event["turn"], event["event"].get("name"))

result = await OneJudge().run(config, "do the work", on_event=watch)
```

The SDK enforces the same grammar outbound that onejudge enforces inbound: a line
it cannot model — bad JSON, an unknown `type` (an SDK older than the `judge_tool`
line is one: it refuses a run whose judge records events), a report that fails the contract, a
stream with no terminal line, or anything written after that line — raises
`ContractError`.

## Related

- [`docs/protocol.md`](protocol.md) — the `CommandProvider` JSON-lines protocol,
  which is a separate, one-request/one-response exchange and is unaffected by this.
- [`docs/contract.md`](contract.md) — the versioned `Report` the terminal line
  carries.
- [`docs/cli.md`](cli.md) — the rest of the `onejudge run` surface.
