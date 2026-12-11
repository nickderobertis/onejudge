# Sealed conversations

A oneharness **confidentiality domain** seals a run: its content stays under the
domain's root, encrypted at rest, and everything it hands outward is
classification and activity only. oneharness's `docs/confidentiality-domains.md`
is the contract for a domain; this page is what a onejudge *conversation* does
when its sides are sealed in one.

A domain is a name and oneharness's policy for it. onejudge decides nothing about
what a domain protects, whom it bills, or which harness it clears: it holds a
conversation to **one** domain and holds everything it emits to the one rule
below.

## One domain per conversation

The simulated user reads every word the worker writes, so a conversation is
sealed only if every side of it is. When a plan is resolved
(`Config::into_plan`), and again when it runs, onejudge reads each harness
side's domain through oneharness's own config loading — the files that side's
turns will name (`worker_config`, or a split's `skill` side; each judge's
`judge_config`), layered as the run layers them, with `ONEHARNESS_DOMAIN`
applied as oneharness applies it.

If any two harness sides differ — a sealed side beside an unsealed one, or two
domains — the run is refused, exit 2, before any turn runs or any harness
starts:

```text
sealed sides differ: worker=acme judge[review]=none
```

Every harness side is named with the domain it resolved to (`none`: unsealed),
the worker first, then each judge by its label. One backend playing both
parties (`kind: oneharness` at the top level) names its judge side
`judge[oneharness]`.

In the library the resolved `Plan` carries `domain: Option<String>`, and
resolution returns `CliError::SealedSidesDiffer(SealedSides)`, whose
`SideDomain { side, domain }` entries are that same list. A run resolves the
domain again from the directory it actually runs in, because an embedder may
move the worktree after building the plan, and holds the run to *that* answer:
files that seal a conversation seal it whatever `Plan::domain` says, and a
`Some` the run's own resolution contradicts is refused.

A conversation no readable side seals resolves as unsealed and runs exactly as
it did before domains existed. A **sealed** conversation with a side whose
configuration cannot be read is refused: that side's domain is unknown.

## Sides a sealed conversation cannot hold

A `kind: command` **worker** hands the whole conversation to a subprocess that
chooses its own harness and model; a `kind: llmlint` judge selects its own
harness. Neither can be held to the domain or its billing. When the plan
resolves as sealed — by any harness side's configuration naming `domain`, or by
`ONEHARNESS_DOMAIN` in onejudge's environment — resolution refuses each such
side, exit 2, before any provider is built or any process starts:

```text
sealed conversation refuses command side worker: it cannot be sealed
sealed conversation refuses llmlint side lint: it cannot be sealed
```

The library returns `CliError::SealedSideRefused { kind, label }`. An unsealed
plan keeps every kind as it always had it.

A sealed harness side also may not name `bin` or `mock_harness`. Both run the
turn in a *spawned* `oneharness`, which prints its outward shape alone; a sealed
turn runs through the linked engine in process, the only seam on which
oneharness hands a caller inside the domain the turn's content.

## Inside the domain

A sealed conversation runs both sides in **one live area**: the one it inherits
from its opener (`Domain::inherited_live`), else one onejudge opens
(`Domain::open_live`) and closes when the conversation ends. An inherited area
is used as it stands and never closed.

**The worktree must be inside that area.** The area is a sealed turn's one
writable directory, and oneharness refuses every sealed turn whose working
directory is outside it. So before any turn, onejudge refuses a conversation
whose worktree (the directory its sides run in) does not lie inside the area,
exit 2, with any area it opened removed:

```text
sealed conversation cannot run in domain `acme`: its worktree is outside the live area it would run in; run it from a worktree inside the area its opener holds
```

The library returns `CliError::Seal` carrying `SealError`'s
`WorktreeOutsideLiveArea`, which names the domain. onejudge never copies or
moves a worktree. An area onejudge opens has a fresh name, so no existing
worktree is inside it. In practice a sealed conversation therefore **inherits**
its area: the opener (an engine, or `oneharness domain exec`) places the
worktree under the area's `work_dir` and hands onejudge `LiveArea::child_env()`.
The stateless judge-side calls that name no worktree (`judge`, `assess`, the
legacy `user` turn) run in onejudge's own working directory, so an embedder that
makes them runs inside the area too.

Every side onejudge starts gets that area's `LiveArea::child_env()`; onejudge
never names the variable the area travels in.

Each side's chain is already its cleared twins, which oneharness resolves from
the domain alone, so onejudge adds no billing or identity rule of its own.

Because both sides are inside the domain, the judge reads the worker's
transcript in full, as it always has. Where its evidence prompt names the
worker's history, a sealed conversation names the sealed one: each worker turn
as `oneharness history show --domain <domain> <history id>`.

A note that interrupts a live turn is dialled on the sealed socket inside the
live area ([control.md](control.md)); the frames exchanged, a refusal's words
included, are kept in the domain.

Before any turn, onejudge opens the domain's store. A domain whose key is
unavailable is refused then (`SealError::Domain`), rather than after a
conversation that would have nowhere to keep its report.

### One process, one domain

The linked oneharness gives a run its live area only through the process
environment. So an area onejudge **opens** is exported into its own process
environment for as long as a conversation needs it, under one process-wide lock,
and restored when the last conversation leaves it. Three consequences, each a
typed `SealError` rather than a silent crossing:

- conversations sealed in the **same** domain in one process share the area the
  first opened, closed when the last ends;
- a conversation sealed in a **different** domain is refused
  (`OtherDomainHeld`);
- an **unsealed** conversation is refused while an exported area is held
  (`BesideSealed`), and a sealed one is refused while an unsealed one is
  running (`BesideUnsealed`) — every turn started in the process reads that
  environment.

An area onejudge opens holds no worktree, so a conversation that opens one is
refused before its first turn (above) and the area is exported only for that
moment. Conversations that inherit one area share it the same way and leave it
open.

An embedder that runs sealed and other conversations at once runs **one process
per sealed conversation**, handing each its area through
`LiveArea::child_env()`. A process that *inherited* an area is in that domain
throughout: nothing is exported and every conversation it runs is sealed there.

### What a sealed conversation does not do

- **Offer a harness process to a spawn hook.** A sealed turn runs in process,
  and an in-process turn has no spawned `oneharness` to offer
  ([spawn-hook.md](spawn-hook.md)). A command judge's process is still offered.
- **Compact while idle.** `Plan::idle_compaction` is not configured for a sealed
  plan: a compaction runs outside the conversation, after its live area is
  gone.
- **Announce a history's location.** `Observation::HistoryBegun` is not
  delivered: every field of it locates the store.

## A command judge inside the domain

The existing `kind: command` judge, speaking [protocol.md](protocol.md)
unchanged, is allowed in a sealed conversation. onejudge adds no judge kind and
no protocol field for it:

- it is spawned with the live area's `LiveArea::child_env()` added to its
  environment, exactly like every harness side, so any oneharness call it makes
  is sealed in the same domain;
- its stdout and stderr are captured, never inherited by onejudge's own
  streams, and fall under the rule below;
- its answer's `message` reaches the sealed worker in full as the next turn.

So a deterministic check can judge a sealed worker's turns, and the worker loops
with it until it passes, with no second judge mechanism.

## One rule for every outward string

When the plan is sealed, **every string onejudge sends outside its domain carries
only classification and activity**: a side's label, outcomes and kinds, an error
`kind`, an exit status or signal, counts, usage and timing. Never prose, tool
arguments or outputs, an `assessment`, a child's stdout or stderr, argv, or a
path under the domain root.

It holds on every surface, through one boundary in the run driver:

| surface | what it carries, sealed |
| --- | --- |
| `--format json` | the sealed `Report` below, or the sealed `FailureReport` |
| `--stream` | `event` / `judge_tool` lines with `kind` and `index` only, then the sealed report |
| `--format text` | each turn drawn from the shaped observations; a worker's event is oneharness's own `domain::shape::event` |
| onejudge's stderr | warnings as counts and classifications; a failure as its classification |
| the watch store and `onejudge watch` | the same shaped lines `run` published |
| the library seam | the returned `Report`, every `Observation`, and every returned error |
| a note's answer | `JudgedWith` and `ConversationCompleted` say `completed`; `MemberSettled` says how the conversation ended, in the tokens below |

### The sealed `Report`

`Report` gains two members, both omitted for an unsealed conversation:

- `domain` — the domain the conversation was sealed in;
- `sealed_report` — a `SealedRef` (`<domain>:onejudge/<id>`) naming the full
  report in the domain store.

With `domain` present, the rest of the report is its outward shape:

- `transcript` is empty;
- `completion_reason` is one of `completed`, `not-completed`, `turn-limit`,
  `failed`, `interrupted` — never the supervisor's explanation. A report says
  `completed` when the supervisor answered completion, `interrupted` when a
  sink stopped the run, `turn-limit` when it ended at its cap without one, and
  `not-completed` otherwise; `failed` is how a note's sender reads a
  conversation that failed, which has no report;
- `settled_reason`, when the run settled, is the settlement's kind — `noop`,
  `turn-limit`, `no-instruction` or `unparseable` — and absent otherwise;
- `verdicts` keep their order, `kind` and `value`, with an empty `criterion` and
  `reason`; there is no `assessment`;
- `judge_decisions` keep each judge's label, `kind`, `decision`, labels and
  `run_id`, with an empty `reason`, a posture's `mode` alone, and events as
  `kind` and `index`;
- `telemetry` keeps timing, usage, each candidate's identity, status, exit code
  and failure kind, and each `history_id`; it carries no `history_file`, no
  native session id, no configuration path and no failure words;
- `processes` keep role, op, pid and the embedder's own group, with an empty
  `program`; `required_skills` keep `name`, `sha256` and deliveries, with an
  empty `skill_md`;
- `control` and `supervisor_control` are `null`; `control_unavailable` is
  `sealed` when a controllable turn was open and `unavailable` when one was
  refused.

`RunSummary` follows it: `done_when` and each eval keep their outcome, with an
empty criterion and reason.

### A sealed failure

A failed run's error is its classification:

```text
run failed: provider error (supervisor): sealed side judge[scan] failed: kind=protocol status=exit:3
```

The side's label (`worker`, `judge[<label>]`), the error kind, and the failed
child's exit status or signal when there was one. The child's stderr — which
`exit_error` and `with_stderr` quote for an unsealed run — is kept in the
domain. `FailureReport` carries `domain` and `sealed_report` beside the shaped
telemetry, processes and decisions; `RunFailure` carries `sealed_report`.

## The full report, in the domain

The document `sealed_report` names is stored in the domain store through
`DomainStore::put`, and read with the domain's key through `DomainStore::get`,
which oneharness audits. It holds:

- `report` (or, for a failed run, `failure`) — the full, unshaped document;
- `children` — every child onejudge ran and captured: its side, op, exit, stdout
  and stderr;
- `harness_reports` — oneharness's full report of every harness turn, the
  harness child's stdout and stderr included;
- `interrupts` — the request and answer of every interrupt onejudge delivered;
- `errors` — the full words of every failure a side returned.

An embedding caller never holds sealed content; a reader cleared for the domain
holds all of it.

## Proof

`crates/onejudge-e2e/tests/sealed.rs` drives the `onejudge` binary and the
library seam over the fake harness, running as a cleared `claude-code` variant
that answers a sealed turn's billing handshake. Every planted string and every
domain root's name carries one token, so one search holds every outward surface
— stdout under each format, stderr, the watch store, `onejudge watch`, the
library's report, observations and errors, and the shared oneharness history —
to carrying none of it, and holds the sealed report to carrying all of it.

The journeys run on Linux, macOS and Windows, except the ones that redirect a
live turn (an interrupt, or a note delivered into one), which need oneharness's
control socket and so are unix-only. On Windows one journey also proves that a
finished or failed conversation leaves no process its harness turns started
running from the live area, which oneharness's Job Object guarantees there; on
unix a descendant that let go of its streams outlives a turn that exited
normally, sealed or not.
