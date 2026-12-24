# The judge side is a list of judges

The supervisor that drives a run — the simulated user that decides, after each
worker turn, whether the work is done or what to do next — is a **panel of
judges**, not one provider. Every judge in the panel runs against the same
worker turn at the same time; the panel waits for all of them; and when any of
them says the work is not done, the worker is handed **one** combined, attributed
message and fixes everything in one turn. An LLM reviewer, a lint run and a
repository's own scripted checks each catch different things, and a panel puts
all of them on one worker at once, at the cost of the slowest judge rather than
the sum.

A panel of **one** judge — which is what every config written before panels
existed builds — is byte-identical to a bare provider: the same transcript, the
same session names, the same usage and the same worker `control` address. It adds
the per-judge record below, and — under `control: true` — the judge's own
`supervisor_control` address, which the release before panels wrote as `null`
(a defect; see [how a panel decides](#how-a-panel-decides)).

This page is the contract. Five parts: the config shape, how a panel decides,
what each surface carries per judge, [what a judge may do](#posture-what-a-judge-may-do),
and the [`llmlint` judge](#the-llmlint-judge)
— a judge that is a lint run rather than a model. The library type is
[`JudgePanel`](../crates/onejudge/src/panel.rs), composed as the judge half of a
`SplitProvider`; the CLI builds one from `judges:`.

## The config shape

```yaml
provider:
  kind: split
  skill: {kind: oneharness, stream: true, control: true}   # the worker side, unchanged
  judges:                                   # one or more; exclusive with `judge:`
    - kind: oneharness                      # the LLM simulated user, exactly as today
      judge_config: oneharness.judge.toml
      label: reviewer                       # optional on any judge entry
    - kind: command                         # a custom script speaking docs/protocol.md
      command: [my-judge, --flag]
    - kind: llmlint                         # one `llmlint` run over the worker's tree
      diff_base: origin/main                # the host's own comparison base (optional)
```

- **`judge:` is the one-element shorthand for `judges: [..]`.** Both spellings
  resolve into one representation (`ProviderSpec::Split { skill, judges }`, a
  `Vec<JudgeSpec { label, provider }>`) and there is exactly one judge-panel code
  path. Naming both, or an empty `judges:`, is a config error naming the field.
- **`label`** is `[A-Za-z0-9_-]+`, unique within the list, and refused anywhere
  but a judge entry. Absent, it is the entry's `kind` for the first judge of that
  kind and `<kind>-<n>` (n ≥ 2, counting judges of that kind in list order,
  labelled ones included) for repeats. A label — explicit or defaulted — that
  another judge already carries is refused.
- Every judge entry is an ordinary provider config, validated as one: the fields
  of its `kind` apply, and a field that does not belong to that kind is refused
  as it always was.
- A config whose `evals` include a numeric eval, or which names an
  `assessment`, while its judge list holds no judge that can score a number or
  write prose (an `oneharness` or `command` judge) is refused, because nothing in
  it can answer. An `llmlint` judge cannot: a list of only llmlint judges is
  refused for either, and beside an LLM judge it is simply left out of them.
- `--judge-config` / `ONEJUDGE_JUDGE_CONFIG` still apply to the top-level
  `provider.judge_config` only; there is no new flag or environment variable.
- An `oneharness` judge entry may also set `instructions` (appended to its
  prompts) and `events` (whether it records its tool events), and a `split` may
  set `allow_writable_judges`; see
  [what a judge may do](#posture-what-a-judge-may-do).

There is no per-judge `done_when`, `persona`, `max_turns` or note routing: those
are the conversation's and reach every judge alike. A judge that cannot use one
ignores it, and its documentation says so.

## How a panel decides

Every judge runs each judge-side operation **concurrently** — one OS thread per
judge, each handed the same query, transcript, notes and evidence — and the panel
returns only after **every** judge has returned. There is no early exit on the
first failure: a judge still running after another has failed is waited for, so
nothing is left running unseen and nothing a judge said is lost.

**`supervise`** (the per-turn decision), combining the judges' outcomes:

| the judges said | the panel returns |
|---|---|
| every judge *completed* | `Completed { reason }` — each judge's reason prefixed `[<label>] `, joined with `; ` |
| at least one *continued* | `Continue { message, reason }` — `message` is, for each judge that did **not** complete, in list order, the header ``## Judge `<label>` (<kind>)``, a blank line, then that judge's own message verbatim; a judge with no usable instruction (`no_instruction` / `unparseable`) contributes its header and one line saying it judged the work incomplete but gave no usable instruction, with its reason. Blocks are separated by one blank line. A judge that completed contributes nothing to `message`. `reason` is attributed as above |
| no judge continued, at least one had *no instruction* | `NoInstruction { reason }`, attributed |
| every non-completed judge was *unparseable* | `Unparseable { problem, answer }`, both attributed over those judges |
| any judge returned an **error** | once every judge has returned, `Error::Provider { context: "supervise[<label>]", message, kind }` — `kind` preserved from that judge's own error, `message` naming, per judge, what it decided or how it failed. That fails the run exactly as a judge transport failure always has: the work stays committed, and the worker is never handed the error as an instruction. **A judge that could not run is never read as a pass.** |

Headers and `[<label>]` prefixes appear only when the panel holds **more than
one** judge; a panel of one hands its judge's outcome through verbatim, which is
what keeps a single-judge configuration's transcript byte-identical to what it
was. Each judge handles its own re-asks (`SUPERVISOR_REASK_LIMIT`) before the
panel sees its outcome.

The other judge-side operations:

- **Boolean `judge`**: every judge; `value` is the conjunction; `reason`
  attributed. **Numeric `judge`**: every judge that can score a number; `value`
  is the **minimum**; `reason` attributed.
- **`assess`**: every judge that can write prose, each text under its `## Judge`
  header, in list order.
- **`simulate_user`** (the legacy op the engine no longer calls): the first judge
  that can play a user.
- Usage is summed across judges. `supervisor_control` is the first judge's — a
  lever over another judge's turn is deferred. That holds on the CLI path and the
  library path alike: before panels existed the CLI's runtime provider never
  forwarded the judge side's answer, so `onejudge run --format json` wrote
  `"supervisor_control": null` for **every** `control: true` config — a defect
  against [control.md](control.md), not behaviour the single-judge byte-identity
  below preserves. The controlled baseline (`tests/golden/single-judge-control/`)
  documents exactly that one difference from 0.8.1.

**Sessions.** With more than one judge, judge *i*'s caller-owned session name is
`<user session>-<label>` (`run-42-user-reviewer`), so each judge keeps its own
harness session; a panel of one hands the bare `<user session>` through,
unchanged. The `session` a `command` judge sees on its supervisor request
([protocol.md](protocol.md)) is therefore the suffixed name.

### Sessions and history names

Every judge-side `oneharness` call is recorded under a history name derived from
the run's **base session** (`Settings::session_name`, the CLI's `--session`,
default `onejudge`). One function computes it — `HistoryScope::name`
(`history_name.rs`) — and every judge-side call site uses it:

| call | bare provider / panel of one | panel of more than one |
|---|---|---|
| supervisor / simulated-user turn | `<base>-user` | `<base>-user-<label>` |
| `judge` — boolean or numeric, with or without evidence | `<base>-judge` | `<base>-judge-<label>` |
| `assess` | `<base>-assess` | `<base>-assess-<label>` |

The supervisor's name is exactly the session the judge is handed, and it
survives the retry that drops `--session` for a harness that cannot bind one.
The engine hands the base to its provider through `Provider::set_history_scope`
before every judge-side entry point; a panel of more than one hands each judge a
copy labelled with its own label, and a panel of one hands it through unchanged.
A provider nothing scoped — a library caller invoking it directly — sets no name,
and oneharness derives one from the prompt as it always has. The worker side's
`<base>-skill` is unchanged. Only the names are new: onejudge still asks
oneharness to record every call (the record is where `history_id` comes from),
so what is recorded, and when, is as it was.

```sh
oneharness history show <base>-user-reviewer --project <worktree> --all   # one judge's decisions
oneharness history show <base>-judge-reviewer --project <worktree> --all  # its eval verdicts
oneharness history show <base>-assess --project <worktree> --all          # a bare judge's assessment
```

From oneharness 0.21.1 these read the last 7 UTC days by default; add
`--since <YYYY-MM-DD>` or `--all-time` for an older run.

## What each surface carries per judge

**`JudgeDecision { judge, kind, decision, reason }`** — `judge` is the label,
`kind` the entry's provider kind (`oneharness`, `command`, `llmlint`, …), `decision` one of
`done` | `continue` | `no_instruction` | `unparseable` | `error`, and `reason`
the judge's own reason (the error's message, for `error`). The panel records one
per judge per supervisor call — the call that failed included — and exposes them
through `Provider::take_judge_decisions`, which the engine drains after every
supervisor call, `Ok` or `Err`. A provider that is not a panel records none, so a
report carrying no decisions was judged by a bare provider; nothing is
synthesized.

**`posture` and `events`** (`schema_version` 14) — for an `oneharness` judge,
the permission mode its evaluator calls ran under and the configuration layer
that set it, and the tool events its harness reported deciding when it asked for
them; see [what a judge may do](#posture-what-a-judge-may-do). Both omitted when
absent, so every other decision is unchanged.

**Report** (`schema_version` 12): `judge_decisions: Vec<JudgedTurn>` with
`JudgedTurn { turn, decisions }`, one per supervisor turn, omitted when empty;
the `FailureReport` carries the same array, the turn that failed included.
`HarnessAttribution`, `SessionLink` and `SpawnedProcess` each gain
`judge: Option<String>` — the label, serialized only when set, and set only by a
panel of more than one judge. See [contract.md](contract.md).

**Observation** (the in-process stream): `Observation::JudgeDecided` (serialized
`type: judge_decided`, carrying `turn`, `judge`, `kind`, `decision`, `reason`) is
delivered once per decision in list order after the supervisor turn's
`TurnOpened` and before its `Message` / `TurnClosed` — and, when the supervisor
call failed, before the error propagates. `Observation::JudgeTool` (serialized
`type: judge_tool`, carrying `turn`, `judge` and `event` — the payload
`Observation::Tool` carries) is delivered once per tool event a judge reported
deciding, after the turn's `TurnOpened` and before that judge's `JudgeDecided`;
a bare provider's arrive under its own label (`oneharness`). An embedder matching
`Observation` exhaustively adds an arm for each.

**The `--stream` NDJSON protocol** is `(event | judge_tool)* result EOF`: a judge
that recorded events publishes each as a `judge_tool` line, and the decisions
reach an SDK on the `result` line's report ([streaming.md](streaming.md)).
The text `--format` prints each judge's decision under the supervisor turn it
belongs to, as `<label>  <decision>  <reason>`, after that judge's tool events
(`<label>: $ …`, drawn by oneharness's renderer). The SDK schema bundle
(`onejudge schema`, `sdk_schema.rs`, the generated Python declarations) carries
every shape above.

## Composing one in the library

```rust
use onejudge::{CommandProvider, JudgeEntry, JudgePanel, OneharnessProvider, SplitProvider};

let panel = JudgePanel::new(vec![
    JudgeEntry::new("reviewer", "oneharness", OneharnessProvider::new()),
    JudgeEntry::new("checks", "command", CommandProvider::new(vec!["my-judge".into()])?),
])?;
let provider = SplitProvider::new(OneharnessProvider::new(), panel);
# Ok::<(), onejudge::Error>(())
```

`JudgePanel::new` enforces the same label rules as the config layer.
`JudgeEntry::with_abilities` declares which operations a judge takes part in
(numeric scoring, prose, playing a user) — every ability by default, and none of
the three for an `LlmlintProvider`. An embedder driving a `Plan` gets the panel
built for it, and `Plan::with_spawn_hook` reaches every judge of it.

## Posture: what a judge may do

An **evaluator** call — a supervisor decision, a verdict or an assessment made
with the worker's tree in hand — runs read-only by default, and that is a
*default*, never an override. onejudge writes a oneharness config holding
`mode = "read-only"` and nothing else (`judge-defaults-v1.toml`, in the user's
runtime or cache directory) and passes it **first**, then the judge's own
`judge_config`:

```
oneharness run … --config <onejudge defaults> --config <judge_config> …   # no --mode
```

In process it is the same list on `RunRequest.config`, with no `mode`. oneharness
folds each later file over the ones before it and its `ONEHARNESS_*` overrides
over every file, so the judge's config, the environment or harness `args` decide
the judge's posture; with no mode configured anywhere it is still read-only —
the defaults file's — and the harness argv is byte-identical to 0.15.0's. A
judge-side call with no worktree (the legacy simulated-user turn)
passes the judge config alone, as it always has. A `bypass = true` in a judge's
config does not beat the defaults: oneharness takes a `mode` from any layer
before a legacy `bypass` from any layer, so say `mode = "bypass"` instead.

**No `judge_config`.** The CLI passes `oneharness.judge.toml` when it is in the
working directory, exactly as before. When it is not — which 0.15.0 passed
anyway and oneharness refused — the judge runs behind the defaults followed by
the files oneharness's own discovery resolves from the worktree (the user file,
then the project file), so a discovered config's `mode` still applies. The
library spells this `OneharnessProvider::with_judge_config_discovery()`.

**Where the mode came from.** onejudge resolves that same list with the linked
core's own loader, environment included, and records it on each judge decision
and each evaluator call's `telemetry.attribution[]` entry as
`posture: { mode, source, config_files }` — `source` is the layer that set the
mode (onejudge's defaults file, the judge's config, a discovered file,
`environment`, or `default`), and it is the file `oneharness config` over the
same list attributes the mode to. A list the linked core cannot read is not
refused by onejudge: the call still passes it, oneharness refuses it with its
own words as it always has, and onejudge warns and records no posture.

**The prompt states no posture.** Every judge, in every mode, is handed the same
evidence contract, headed `EVIDENCE CONTRACT` (`EVIDENCE_PROMPT_MARKER`): `[tool]`
lines are abbreviated summaries, so their silence is not evidence; inspect files,
git state and full history; verify the work yourself — read the commit log, run
the tests; and before the final answer request exactly `{"tool":"git_status"}` or
`{"tool":"git_diff"}`, no other member. What a judge may do to the tree is its
oneharness mode's to **enforce**, never the prompt's to assert: a prompt that
restated it could only disagree with the mode — a read-only Codex judge, which
reads through its shell, was told never to use one. The JSON answer format is
unchanged. A judge's **`instructions`** are appended
to every evaluator prompt it is handed, as `Instructions for this judge:` — what
to verify and how — and to no other judge's.

**Events.** A judge's **`events`** (default: on exactly when its effective mode
is neither `read-only` nor `plan`) asks its harness for tool events; they land
on its decision's `events`, reach an observer as `Observation::JudgeTool`, and
are published as `judge_tool` lines under `--stream`. `events: false` silences a
writable judge; `events: true` records a read-only one's.

**Writable judges in a panel.** Panel judges run **at the same time against one
worktree**. A judge that can change the tree races the other judges' reads —
one may judge a tree another is halfway through changing — and it changes the
tree the worker continues from, so the next worker turn starts from edits no
worker made. So a panel of more than one judge in which any judge's effective
mode is writable is **refused when the config resolves**, naming the judge, its
mode and the layer that set it, before any harness runs — unless the `split`
sets `allow_writable_judges: true`, which accepts both hazards. A single judge
has no one to race and is never refused; the worker still continues from
whatever it left, which its `instructions` should say not to do.

## Images a judge is handed

A judge told only where an image is may never open it. So every judge-side turn of
an `oneharness` judge — supervisor decision, re-ask, evidence follow-up, verdict,
assessment — **attaches** the images it judges, through oneharness's `--image`
(`RunRequest::images` in process). oneharness labels each with its absolute path
and cuts one a harness would shrink into full-resolution parts. There is no flag.

- **Which, in order.** First every artifact named directly (`user.artifacts`,
  `--artifact`, `EvidenceContext::artifacts`) that is a PNG, JPEG, GIF or WebP file
  by content, in the order named. Then every such file the worktree's change adds
  or modifies, in path order: tracked files changed since the conversation opened,
  committed or not, and untracked files Git does not ignore. Each path once. A
  directory artifact's files are listed and not attached.
- **Measured from the opening.** The change is measured from the commit `HEAD`
  named when the conversation opened, so an image an earlier run committed on the
  same branch is attached only when it is named as an artifact.
- **Chosen per call.** Each call reads the evidence as it is then, so an image the
  worker adds in its second turn reaches every judge-side call after it.
- **As many as fit.** The turn takes as many from the front as
  `oneharness_core::io::lean::images_fitting` says every harness of the judge's
  chain carries. Each change-set image left out is listed under
  `IMAGES NOT ATTACHED`. Named artifacts that alone do not fit fail the turn,
  naming the count and the cap, and run no harness.
- **On Windows, a spawned `oneharness` takes fewer.** Each image is a path on its
  command line, which Windows ends at 32,767 characters: a few hundred images fail
  the turn as a spawn error. The linked engine has no such limit.
- **What it asks of the judge's harness.** One with no image input cannot take the
  turn: a fallback chain moves past it, and a judge with no other candidate fails.
  A spawned `oneharness` older than onejudge's floor is refused before the turn.
  A turn with images is not controllable: `supervisor_control_unavailable` says so.

With nothing to attach, every prompt is byte for byte what it was. A provider that
composes others forwards `Provider::conversation_opened` to its judge side, which is
where the opening commit is read. The journeys are `judge_images.rs` and
`judge_only.rs` in `onejudge-cli-e2e`, and `judge_images.rs` in `onejudge`'s own
tests, which holds the linked engine to what the spawned CLI delivers.

## A command judge in a sealed conversation

A conversation sealed in a oneharness confidentiality domain refuses an
`llmlint` judge, which selects its own harness, and allows a `command` judge,
which onejudge starts inside the conversation's live area with its stdout and
stderr captured. Its `message` reaches the sealed worker in full; nothing it
printed leaves the domain. [sealed.md](sealed.md#a-command-judge-inside-the-domain)
is the contract.

## The llmlint judge

`kind: llmlint` is a judge that is not a model's opinion: its whole verdict is one
[`llmlint`](https://github.com/nickderobertis/llmlint) run over the worker's tree.
A run with failing rules is a *not done* decision whose message to the worker is
llmlint's own evaluation output; a run with no failing rules is *done*; and a run
that could not complete is an error of the turn that is never mistaken for
either. It is the judged lint tier a repository already runs at its merge path,
moved inside the loop — so a worker is pushed back on its findings turn by turn
rather than discovering them when it pushes.

**onejudge links no llmlint crate: the boundary is the process.** It needs
`llmlint` installed on the host, and the contract is llmlint's documented exit
codes — `0` every rule holds, `1` at least one violation, `2` the run could not
complete. The library type is
[`LlmlintProvider`](../crates/onejudge/src/llmlint.rs); the CLI builds one from a
judge entry:

```yaml
    - kind: llmlint
      label: lint                     # optional, as on any judge entry
      bin: llmlint                    # the executable (default `llmlint`, on PATH)
      config: llmlint.strict.yml      # `-c <path>`; omit for llmlint's own discovery
      diff_base: origin/main          # `--diff --diff-base <ref>`; omit to lint the tree
      args: [--rule, no_todo]         # appended to every run
```

- **Probed when built, against a floor.** Building the provider runs
  `<bin> --version` (through the spawn seam, like every process onejudge
  creates). A spawn failure, an executable that does not answer, or one whose
  version is older than **llmlint 0.4.3** (`LLMLINT_MIN_VERSION` — the first
  release whose `lint` takes `--label`, which every run passes) or cannot be read
  is `Error::Provider { kind: spawn }` naming the binary, the `bin` field and, for
  a version refusal, the installed version and the floor — which `onejudge run`
  reports as a config error (exit 2) before any turn. An absent or too-old
  `llmlint` is therefore a loud error at the boundary, never a silent pass and
  never a run failing every turn with llmlint's usage error.
  `scripts/setup-llmlint.sh` installs at the same floor (`LLMLINT_MIN`), and a
  unit test fails when the two numbers differ.
- **One `lint` run per decision.** Each `supervise` and each boolean `judge` runs
  `<bin> lint --cwd <worktree> --format human --color never --progress never
  [-c <config>] [--diff --diff-base <ref>] [--label session=<base>]
  --label judge=<label> --label turn=<n> [<args>…]` with stdin closed, stdout and
  stderr captured, and the environment inherited. The caller's `args` stay last,
  so a `--label` of the same key there wins. `<worktree>` is the worker's
  tree — the supervisor query's `worktree`, or the evidence context's for a
  judgement; a judgement handed no worktree is `Error::Invalid`. onejudge does
  **no base auto-detection: a host wiring a stack passes its own comparison base
  in `diff_base`**, and without one llmlint judges the whole tree.
- **A judge-only run lints the material, not the tree.** Under `onejudge run
  --judge-only` (`Engine::judge_only`) the one decision runs `<bin> lint --cwd
  <root> … [-c <config>] [--label …] [<args>…] <file>`: `<file>` is the judge
  input and `<root>` the directory it lies under — the worktree for a file under
  it that still holds the text read from it, else a scratch directory holding only that file, removed afterwards — and
  `--diff` is never passed, because the material is not a change to any tree. A
  relative `config` still names the file it named from where onejudge runs. A
  scratch root holds no llmlint configuration to discover, so material off the
  worktree needs the judge's own `config`, refused before llmlint runs otherwise.
  A clean exit whose summary judged no rule (`0 failed, 0 passed, …`) — none of
  its globs select the file — is an error, never a pass
  ([cli.md](cli.md#judge-only-mode)).
- **Every run is labelled** so it can be found in llmlint's own history
  (`llmlint history --label session=<base>`): `session` is the run's base session
  (`--session`, default `onejudge` — the base the history names above derive
  from), omitted when the provider was given none; `judge` is the judge's panel
  label, the same string as its `judge_decisions` entry's `judge` (`llmlint` for a
  provider outside a panel); `turn` is the 1-based index of the latest assistant
  turn the call decides on — for `supervise`, the `JudgedTurn.turn` the decision
  is recorded under; for a `judge`, the last assistant turn of the transcript it
  is handed. A value llmlint's label grammar would refuse (empty, over 256 code
  points, or holding a control character — a `--session` with a tab, say) is an
  error of the turn, `Error::Provider { kind: other }` naming the label, with no
  llmlint run: a label is never silently dropped.
- **Each decision links to its run.** llmlint ends a run it recorded with a
  results pointer on stderr, ``See full results with `llmlint history <id>` ``,
  suffixed ` (labels: k=v, …)` for a labelled run. onejudge reads the id as the
  text between ``See full results with `llmlint history `` and the next backtick,
  on a line *beginning* with that prefix; the suffix and every other stderr line
  are ignored. The judge's `judge_decisions` entry then carries `labels` — exactly
  the labels that run was passed, its own `args`' `--label`s included — and
  `run_id`, the parsed id, so `llmlint history <run_id>` shows the run behind the
  decision; the text output prints that command on the line under it. Both are
  recorded on an `error` decision too whenever known, both are omitted when
  absent, and only `kind: llmlint` fills them. A run that wrote no pointer
  (history disabled, or it died before recording) has no `run_id` and decides as
  it always did.
- **Exit 0** → `Completed { reason }` / a boolean verdict of `true`, the reason
  being the report's summary line (the last non-empty line of stdout).
  **Exit 1** → `Continue { message, reason }` / a verdict of `false`: `message` is
  stdout verbatim with trailing whitespace trimmed — the worker sees llmlint's
  own evaluation output, never a paraphrase — and `reason` the summary line. An
  exit 1 (or 0) with **no** stdout is `Error::Provider { kind: protocol }`: there
  is nothing to hand the worker and no line to complete on, and a vacuous pass is
  never minted for it.
- **Exit 2, any other exit code, death by signal, or a spawn failure** →
  `Error::Provider { context: "supervise" | "judge", kind: spawn for a spawn
  failure and other otherwise, message: "llmlint could not complete (exit
  <code>): <stderr then stdout, bounded>" }` — never `Completed`, never
  `Continue`. In a panel that fails the run as any judge error does: after every
  other judge has returned, naming the judge, with the work kept.
- **What it cannot answer it refuses.** `respond`, `respond_streaming`,
  `simulate_user`, numeric `judge` and `assess` are `Error::Invalid`. The config
  layer keeps the engine from reaching them: `kind: llmlint` is valid **only as a
  judge entry** — refused as the top-level provider, under a split's `skill:`,
  and as the `--provider` / `ONEJUDGE_PROVIDER` override — and every field of
  another kind under it (`judge_config`, `stream`, `control`, `mock_harness`,
  `command`, `skill`, `judge`, `judges`) is refused naming the field, as
  `config`, `diff_base` and `args` are under any other kind. In a panel it takes
  part in `supervise` and boolean `judge` and is left out of numeric `judge`,
  `assess` and `simulate_user`.
- **On the record like any other process.** Each run records one judge-side
  telemetry invocation (role `judge`, `tool_ms` the run's wall time, no
  candidates — llmlint's harness selection is its own) and one
  `SpawnedProcess { role: judge, op: "supervise" | "judge", program: <bin> }`
  through the spawn hook, so an embedder's group teardown reaches a running
  llmlint; a child whose call unwinds before it was reaped is killed. Its
  decisions carry `kind: llmlint`, `labels` and `run_id` on `judge_decisions`.

The proof is the `onejudge-fake-llmlint` double — a stand-in for the `llmlint`
CLI, scripted through the environment — driven by `tests/e2e.rs` through the real
engine (exit 1 verbatim under the header with the exact argv, exit 0 completing on
the summary line, exit 2 / a signal / a missing report as the classified errors,
every refused operation through the public trait, a spawn hook reaching the run)
and by `tests/cli.rs` through the plan driver and the built binary (an LLM judge
stacked on llmlint where only llmlint fails, an absent executable refused at plan
build with no turn run, and every placement and field refusal). The double
accepts `--label`, writes the results pointer in both of llmlint's forms, and
answers a scriptable `--version`, so the gate holds the label argv over a
two-judge panel across two supervisor turns, the pointer parse (labelled,
unlabelled, absent, beside an error), a refused label value and the floor
refusal without llmlint installed. `tests/llmlint_real.rs` (`just
test-llmlint`, the `llmlint-real` CI job) then drives the built CLI against the
**released** llmlint — a rule matching no file, so no model call — and finds
each decision's run through `llmlint history --label session=<base>` with the
same `run_id`.

## Proof

`tests/e2e.rs` drives a two-judge panel of the echo double through the real
engine over real subprocesses: every judge done, one continuing, several
continuing, one failing while another is still running (the panel waits, the
error names the judge, both decisions are on the record), two judges genuinely
overlapping in time (a wall-clock bound below the sum of their sleeps, and their
stamped intervals intersect), and a panel of one attributing nothing.
`tests/cli.rs` drives the same panel through the plan driver and the built
binary, and replays the two checked-in single-judge baselines
(`tests/golden/single-judge/` and, with `control: true` on both sides,
`tests/golden/single-judge-control/` — both captured from the released 0.8.1 by
`scripts/capture-single-judge-baseline.sh`) to prove a panel of one is
byte-identical to what came before it, save the `supervisor_control` the release
omitted. `panel.rs` unit-tests the decision table.

The posture journeys in `tests/cli.rs` drive the built binary on both seams —
the linked engine, and a spawned `onejudge-fake-oneharness` in its engine mode,
which runs the same core on the argv onejudge spawned it with — down to
`onejudge-fake-harness`, which records every harness invocation. A judge left at
its default is held to `tests/golden/judge-posture-one-contract/` (captured by
`scripts/capture-judge-posture-baseline.sh`), and to the released 0.15.0's
harness argv (`tests/golden/judge-posture-0.15.0/`) with only the evidence
contract swapped in its prompts; a `read-only` and a `default` judge in one
panel are handed the same contract; an `auto` judge's argv, prompt,
recorded events and `judge_tool` lines, an `ONEHARNESS_MODE` override, the
discovery fallback, `instructions`, `events` both ways, the writable-panel
refusal and the order of `JudgeTool` observations are each proven there, with
`oneharness config` over the same list naming the same source.
