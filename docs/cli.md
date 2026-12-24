# The `onejudge` CLI

The same engine that *tests* a skill can *drive real work*: point it at a harness,
hand it a task, and let an LLM-driven **simulated user act as a supervisor** that
keeps the harness going — pushing back, asking for verification, re-prompting —
until a `done_when` condition holds or `max_turns` is hit. One supervisor harness
invocation after each ordinary nonterminal worker turn decides completion and, if
needed, returns the exact next user message. Its prompt contains compact
normalized tool summaries rather than raw dumps. Worker-side calls are recorded;
the worktree-inheriting judge may inspect full events on demand with `oneharness
history show <session>-skill --project <worktree> --format text`. Stateless final
boolean/numeric eval calls remain separate. The simulated reviewer
catches "I'm done" claims that aren't and steers the worker to finish, which is a
practical way to complete longer tasks and get higher accuracy on harder ones than
a single-shot prompt.

This is a different framing from a test framework: run **one task** to completion
(the transcript + result), not a matrix of cases-as-assertions (pass/fail).

## Install

The binary is behind the non-default `cli` feature, so a library consumer never
pays for clap or a YAML parser.

```sh
# From source (needs a Rust toolchain):
cargo install onejudge --features cli

# Or download a prebuilt release archive:
curl -fsSL https://raw.githubusercontent.com/nickderobertis/onejudge/main/install.sh | bash
```

`install.sh` honors `ONEJUDGE_INSTALL_DIR` (default `~/.local/bin`) and
`ONEJUDGE_VERSION` (default `latest`). On Windows, download the `.zip` from the
[releases page](https://github.com/nickderobertis/onejudge/releases) or use
`cargo install`.

`install.sh`'s os/arch map is the list of hosts with a prebuilt archive, held to
the release workflow's producers by `just check-release-targets`. It refuses a
host outside that map — Intel macOS among them, since its archives are no longer
built — so build from source there with `cargo install`.

## Commands

```
onejudge run [CONFIG.yaml] [overrides]   # drive one task to completion
onejudge run [CONFIG.yaml] --judge-only --judge-input <PATH|->
                                         # judge a document, no agent side
onejudge compact [CONFIG.yaml] [overrides]
                                         # compact each idle side over its threshold
onejudge init [PATH]                     # scaffold onejudge.yaml + oneharness configs
onejudge schema                          # print the annotated config
onejudge --help
```

**Harness/model selection lives in oneharness's config, not onejudge.** The worker
side runs under oneharness's discovered `oneharness.toml` — or, when
`provider.worker_config` names one, under exactly that file — and the judge /
simulated-user side runs under a separately-named config (`provider.judge_config`,
default `oneharness.judge.toml`, passed as `oneharness run --config <path>`).
`onejudge init` scaffolds all three by shelling out to `oneharness init` (needs
oneharness **0.41.0+**): it runs `oneharness init oneharness.toml` and `oneharness
init oneharness.judge.toml`, then writes the loop-only `onejudge.yaml`. Pass
`--oneharness-bin <path>` if `oneharness` is not on `PATH`, and `--force` to
overwrite existing files. To change the harness or model, edit those `.toml`
files (or use oneharness's own `ONEHARNESS_*` env overrides) — not `onejudge.yaml`.

`run` reads `./onejudge.yaml` when no config path is given. Config resolves in
four tiers — **a flag beats the matching `ONEJUDGE_*` env var, which beats the
file, which beats the built-in default**:

| flag | `ONEJUDGE_*` env | overrides |
|------|------------------|-----------|
| `--judge-config` | `ONEJUDGE_JUDGE_CONFIG` | the judge/simulated-user oneharness `--config` file |
| `--worker-config` | `ONEJUDGE_WORKER_CONFIG` | `worker_config` on the provider that runs the worker side — the top-level `oneharness` provider or a `split`'s `oneharness` `skill:`; refused, naming the flag, on any other |
| `--skill` | `ONEJUDGE_SKILL` | a skill directory (with `SKILL.md`) whose body seeds the system prompt |
| `--system-prompt` | `ONEJUDGE_SYSTEM_PROMPT` | extra system-prompt text (prepended to the skill body) |
| `--task` (`-` = stdin) | `ONEJUDGE_TASK` | the task (the env value is always literal — no stdin) |
| `--persona` | `ONEJUDGE_PERSONA` | the simulated user's persona |
| `--done-when` | `ONEJUDGE_DONE_WHEN` | the completion condition |
| `--max-turns` | `ONEJUDGE_MAX_TURNS` | the assistant-turn cap |
| `--artifact` (repeatable) | `ONEJUDGE_ARTIFACTS` (separated like `PATH`: `:` on unix, `;` on Windows) | replaces `user.artifacts`, the files/directories the judge side reads directly |
| `--require-skill` (repeatable) | — | replaces `required_skills`, the repository skills the worker must use ([required skills](#required-skills)) |
| `--session` | `ONEJUDGE_SESSION` | the caller-owned session name (default `onejudge`); every party's history is named after it ([finding each party's turns](#finding-each-partys-turns)) |
| `--provider` | `ONEJUDGE_PROVIDER` | just the backend kind (`oneharness`/`command`/`split`; `llmlint` is a judge entry only and is refused here) |
| `--format` | — | `text` (default; `human` is an alias) or `json` |
| `--stream` | — | stream the run as it happens: under `--format json` the [streamed protocol](streaming.md) on stdout (refuses `--output`); `text` is already live |
| `--output`, `-o` | — | write the final result to a file instead of stdout: the report under `json`, the whole text of the run under `text` (whose live lines then go to stderr) |
| `--judge-only` | — | run no agent side: the judge side judges `--judge-input` once ([judge-only mode](#judge-only-mode)); needs `--judge-input` |
| `--judge-input` (`-` = stdin) | — | the material a `--judge-only` run judges: a file's path, or `-` for stdin; needs `--judge-only` |

Each `ONEJUDGE_*` variable is the flag name in upper-snake-case, except that the
repeatable `--artifact` takes its whole list from the plural `ONEJUDGE_ARTIFACTS`
and `--require-skill` has no variable at all.
An empty value
is treated as unset. Like the flags, they are validated at the boundary: a
non-integer `ONEJUDGE_MAX_TURNS` or an unknown `ONEJUDGE_PROVIDER` is a loud
error (exit 2), never a silent fallback. This mirrors oneharness's own
`ONEHARNESS_*` overrides — note the two prefixes are distinct: `ONEJUDGE_*`
configures the loop, `ONEHARNESS_*` configures the harness/model underneath it.

Supplying `--persona` / `--done-when` / `--max-turns` / `--artifact` (by flag or
env) implies a simulated user even if the config had none.

## Judge-only mode

`onejudge run [CONFIG] --judge-only --judge-input <PATH|->` asks the judge side
for one verdict on a document — a plan, a mid-run correction, any material held
to a bar — with **no agent side**: no worker turn is run, and no worker harness
is started. It is the same command reading the same config: every flag above
keeps its meaning, and the result is the one a normal run returns.

- **Who judges:** the judge side the config declares — a `split`'s `judge:` or
  `judges:` panel, `llmlint` judges included (or the single provider of a
  non-`split` config). A panel judges concurrently and combines exactly as it
  does after a worker turn ([judges.md](judges.md)).
- **What they judge:** the judge input — the file's text, or stdin under `-` —
  stands where a worker's reply would, answering the task (`--task` / `task:`;
  optional here, defaulting to `Produce the material under review.`). The bar is
  the run's: the persona, `done_when` and any criterion a note bound, and the
  `--artifact` / `user.artifacts` paths are named as evidence exactly as in a
  normal run. A config with no `user:` is judged against its task under a
  reviewer persona.
- **Once:** one supervisor decision, and it is the verdict. `done_when` is not
  re-judged — that would be a second judgement of the same material — so the
  decision is recorded as the report's boolean verdict on the bar (its criterion
  the `done_when`, else `the original task is complete`), with the completion
  reason or the judges' combined finding as its reason. Configured `evals` and
  the `assessment` are scored against that transcript as in a normal run.
- **An `llmlint` judge** lints the judge input itself, as the one file it is
  named (`llmlint lint … <file>`), never `--diff`. Every judge judges the text
  read when the run started: a file under the worktree that still holds it is
  linted where it lies, from the worktree; anything else (stdin, a file outside
  the worktree, or one that changed after it was read) is that text written under
  its own name — `judge-input.md` for stdin — to a
  scratch directory removed afterwards, and linted from there, so that judge
  needs its own `config:` (there is nothing to discover in a scratch directory).
  An llmlint run that judged no rule against the input — none of its globs
  select the file — is an error, never a pass.

The **report** is the versioned `Report` a normal run writes, with no new field:
the transcript is the task, the judge input as the assistant's turn, and — when
the judges found the work incomplete — their finding as the user turn a worker
would have been handed; `completion_reason` on a pass; `judge_decisions` per
judge; `telemetry` attributing no agent invocation. The **exit codes** are a
normal run's: `0` when the judges declared it complete (and every boolean eval
passed), `1` when they did not, `2` when it could not be judged (a judge that
failed or never answered, a judge input that cannot be read). `--format text`,
`--stream` and `onejudge watch` show the one supervisor turn as they show any.

In the library the same mode is `Plan::with_judge_input(JudgeInput)` on any
`onejudge::cli::run_plan*` entry point, or `Engine::judge_only` /
`Engine::judge_only_observing` for an embedder that builds its providers itself;
`JudgeInput::text` takes in-memory material (`.named("plan.md")` to choose the
file name a linter sees) and `JudgeInput::from_path` a file.

## Finding each party's turns

By default, every `oneharness` call a run makes is recorded in oneharness's history store
under a name derived from the run's session — `--session`, default `onejudge`,
written *base* below — so one run's turns of one party are found by name rather
than by the prompt's first words:

| party | history name | a panel of more than one judge |
|---|---|---|
| the worker | `<base>-skill` | — |
| the supervisor (each per-turn decision) | `<base>-user` | `<base>-user-<label>` |
| an eval verdict (boolean or numeric) | `<base>-judge` | `<base>-judge-<label>` |
| the assessment | `<base>-assess` | `<base>-assess-<label>` |

A bare `oneharness` provider and a panel of one judge carry no label. The
supervisor's name is the session it is handed, and it is kept when a harness
that cannot bind a session is retried without `--session`. Each is found with:

```sh
oneharness history show <base>-user-reviewer --project <worktree> --all
```

`--all` because the name recurs across the run's turns (and across runs sharing
a session); `--project` is the skill's working directory, which every judge-side
call runs in. From oneharness 0.21.1 the lookup reads the last 7 UTC days by
default; add `--since <YYYY-MM-DD>` or `--all-time` for an older run.
onejudge defaults history on for both parties, because that record is where the
report's `history_id` comes from. A side's own oneharness config can set
`history = false` to disable it; the normal `ONEHARNESS_HISTORY` environment
override also applies. [judges.md](judges.md#sessions-and-history-names) is
the contract.

## Compacting an idle conversation

`onejudge compact` compacts each side of a conversation that is over its
`idle_compact` threshold — between two `onejudge run` invocations continued under
one `session`, when nothing is running. It reads the config file and the overrides
exactly as `run` does (the config path, `--session`, `--judge-config`,
`--worker-config`, `--skill`, `--persona`, `--done-when`, `--provider`, and the
`ONEJUDGE_*` environment), builds the same plan, and calls its idle-compaction
handle once; it has no logic of its own. A config with no `task` is fine here.

```
onejudge run onejudge.yaml          # turns under `session`
onejudge compact onejudge.yaml      # compact each idle side over its threshold
onejudge run onejudge.yaml          # each side resumes its compacted conversation
```

It prints one JSON array on stdout, one outcome per configured side (`side`,
`judge`, `session`, `threshold`, `status`, `context_tokens`,
`context_tokens_after`, `reason`), and exits **0** when no side is `failed`,
`unread` or `cancelled`, **1** when one is, and **2** on a usage or config error.
A side run through a named `oneharness` binary (its provider's `bin`) needs
oneharness **0.32.6+**, the first release with both `session context` and
`compact`; an older one reports that side `unread`.
Which conversation each side is, and every status, is in
[idle-compact.md](idle-compact.md).

## Output and exit code

- **`--format text` (default; `human` is an alias):** the run, printed to stdout
  **as it happens** — a rule per turn, the worker's events and words, each
  judge's tool events and decision (with `llmlint history <run_id>` under an
  llmlint judge's), the feedback handed back, then a closing summary: status
  (completed / hit the turn cap / settled — see below), completion check, usage,
  eval verdicts and assessment. The worker's events are drawn by oneharness's own
  renderer (`oneharness_core::domain::render::render_event`), so a command, a
  file change, the worker's text (`› …`) and its reasoning (`(thinking) …`) read
  exactly as `oneharness run --stream --format text` prints them; each call is
  drawn once. A judge's tool events go through the same renderer, prefixed with
  its label. For example:

  ```text
  ── turn 1 · worker ─────────────────────────────────────────────
  task: add appointment rescheduling
  (thinking) the scheduling intent owns this
  $ rg --files practices | rg -i reschedul
  ✎ practices/pulsemd/intents/scheduling/voice/prompt.md
  › Added the reschedule tool and prompt flow.
    done in 7m37s · codex (gpt-6-sol) · Added appointment rescheduling.
  ── turn 1 · judges ─────────────────────────────────────────────
  lint  continue  1 failed, 3 passed, 0 skipped, 0 not relevant
    llmlint history 20260929T064026Z-c80a9
  reviewer  done  The edits add rescheduling where it belongs.
  feedback → worker: ## Judge `lint` (llmlint)
  …
  ── done: completed after 2 turns (12m04s) ──────────────────────
  Status: completed
  ```
- **`--format json`:** the versioned [`Report`](contract.md) — transcript +
  verdicts + usage, stamped with `schema_version`. This reuses onejudge's existing
  wire contract; it is not a new one.
- **`--format json --stream`:** the same report, preceded by one NDJSON
  `{"type":"event",…}` line per tool event **as it happens** — so a consumer can
  watch a 600–2000 second turn instead of waiting it out. See
  [streaming.md](streaming.md).
- **A run that fails under `--format json`:** a versioned
  [`FailureReport`](contract.md#when-a-run-fails) where the report would have gone
  — the classified error plus the telemetry the run had recorded, including which
  harness identities were attempted and why each was refused. Under `--stream` it
  goes to **stderr** as one compact JSON line instead, so stdout stays exactly the
  `event* result EOF` protocol. Under `--format text` the run's closing line
  says it failed and the error goes to stderr.

A plan whose sides resolve to different confidentiality domains, or that is
sealed and holds a side that cannot be, exits 2 before any turn; a **sealed**
run prints the outward shape of all of the above — classification and activity
only — and names where the full report is kept. See [sealed.md](sealed.md).

## Watching a run from another terminal

Every run — whatever it prints — publishes each observation it emits, then its
result, to a durable stream named after its `--session`, over the same
`onemessagebus` onejudge carries [notes](notes.md) on. `onejudge watch` follows
it from a second process:

```sh
onejudge watch <session>                 # the run as `onejudge run` prints it
onejudge watch <session> --format json   # each observation, then the result, as NDJSON
```

`watch` replays the session from its first observation — so it can start at any
point, even after the run has finished — then follows it to the result and exits
with the run's own exit code. It waits for a run when there is none yet. A new
run under a session name starts that session's stream afresh, so a watch never
mixes an earlier run's observations into the current one's; a watch whose run is
replaced before it finishes says so and exits `2`. Under `--format json` each
line is one serialized `Observation` (`turn_opened`, `tool`, `action`, `message`,
`turn_closed`, `judge_decided`, `judge_tool` — the shapes in the SDK schema
bundle), then a terminal `{"type":"result",…}` carrying `exit_code`,
`elapsed_ms`, the completion check, the evals and the versioned `report`, or a
`{"type":"failure",…}` carrying the [`FailureReport`](contract.md#when-a-run-fails).

The streams are kept in `ONEJUDGE_WATCH_DIR` when it is set, else under a
per-user state directory (`$XDG_STATE_HOME`, `~/.local/state`, or
`%LOCALAPPDATA%`) at `onejudge/watch/<working directory>` — so run `watch` from
the directory the run was started in, or give both the same
`ONEJUDGE_WATCH_DIR`. One log per session name is kept: a run removes its
session's previous one.

Every oneharness run onejudge starts is also **labelled** `session=<session>`,
`turn=<n>`, `role=worker|supervisor|judge`, and `judge=<label>` on a judge-side
run (the same keys an [llmlint judge](judges.md#the-llmlint-judge)'s runs carry),
so `oneharness history watch --label session=<session>` selects one run's
harness activity without onejudge.

Every judged run reports, under `telemetry.attribution`, which harness identities
each invocation attempted, on which **side** (the worker, recorded as `agent`, vs the judge), which one ran, and
which a fallback chain routed around and why — so a failure is attributable to a
side and an identity without parsing a message.

It also reports, under `processes`, every OS process the run spawned — side, op,
program, and pid — plus the group an in-process embedder's
[`SpawnHook`](spawn-hook.md) placed it in. The CLI installs no hook, so its
records carry no `group`: onejudge never names a group it did not observe. An
embedder driving the same run **in-process** installs one on the plan
(`Plan::with_spawn_hook`), and the groups it names then appear in exactly these
records. The same array rides on the `FailureReport`, so a caller cleaning up
after a failed run can still name what was created.

The **exit code** is `0` only when the task **completed** and every **boolean**
eval passed. A run that hits `max_turns` without satisfying `done_when`, or whose
boolean eval fails, exits `1`. Numeric evals are score-and-report — they never
fail the run (there is no threshold to fail against). A bad config / usage error
exits `2`.

Completion is decided by **re-judging `done_when` against the final transcript**
(the loop's own mid-run check can be preempted by the turn cap), so the exit code
reflects whether the task actually finished. Without a `done_when`, a run is
"completed" when the loop ended before the cap (the worker declared done, the user
stopped, or a single-turn run answered once) or the one final supervisor turn a
note the judge has not yet held earns at the cap decided completion
([notes.md](notes.md)) — with one exception: a **settled** run. That is a run whose loop ended on the work it already had: because the
supervisor judged the work incomplete and then named no next instruction to act on
(even asked again), because the supervisor answered in neither documented shape
(even asked again with the shape restated), or because the exchanges stopped
moving — consecutive turns that recorded no tool activity and gave the same tiny
answer to the same tiny instruction, or because that final supervisor turn asked
for more work than the cap allows. Either way it keeps the work it produced but
is reported `incomplete — <reason>` and exits `1`, and the reason is on the report
as `settled_reason` ([contract.md](contract.md)).

## Config

The authoritative, annotated config is what **`onejudge schema`** prints (and what
`onejudge init` writes) — a single tested source (`starter.yaml`), so this page
describes the fields rather than restating the YAML that would then drift from it.

Top-level keys:

| key | purpose |
|-----|---------|
| `provider` | which backend runs the harness: `kind` is `oneharness` (`bin`, `judge_config`, `worker_config`, `instructions`, `events`, `stream`, `control`, `mock_harness`), `command` (`command: [...]`), or `split` (a `skill:` **sub-provider** — distinct from the top-level `skill:` below — plus the judge side as a **list**: `judges: [..]`, one or more entries each with an optional `label`, or `judge:` as the one-element shorthand, and `allow_writable_judges`; see [judges.md](judges.md)). A judge entry may also be `llmlint` (`bin`, `config`, `diff_base`, `args`) — a judge that is one `llmlint` run over the worker's tree, valid nowhere but a judge entry |
| `skill` | a skill directory (containing `SKILL.md`) whose body seeds the system prompt, resolved relative to the config file; optional |
| `system_prompt` | extra system-prompt text; used alone, or prepended before a `skill` body when both are set; optional |
| `required_skills` | repository skills, by name, the worker must use and the judge side holds it to ([required skills](#required-skills)); empty by default |
| `task` | the task to drive to completion (or supply via `--task`) |
| `user` | the simulated supervisor: `persona`, `done_when`, `max_turns`, `settle_on_noop`, `artifacts` (omit for a single-turn run) |

`user.artifacts` names the work a judge should read directly when `git_status` and
`git_diff` cannot show it — a design document under a gitignored `.plans/`, say.
Each entry is a file or directory; an absolute path is used as written and a
relative one resolves against the skill's working directory. Every judge-side
prompt (supervisor, eval judge, assessment) then lists each resolved path, says
the artifacts may be untracked or gitignored and are read directly, names an entry that does not exist as not existing (the run continues),
and lists a directory's files newest-modified first — at most 50, with a line
counting the rest. The listing is re-read on every judge-side turn. Empty (the
default) leaves every prompt unchanged; the read-only tool allowlist and the
`git_status` / `git_diff` requests are the same either way. An artifact that is a
PNG, JPEG, GIF or WebP file, by content, is also **attached** to every judge-side
turn as an image, and its line says so; so are the images the run's change adds or
modifies ([judges.md](judges.md#images-a-judge-is-handed)). A directory's images
are listed and not attached: name the files.
| `session` | the caller-owned session name threaded across turns, and the base of every party's history name |
| `agent_session` | the session the worker's turns are threaded under instead of the one derived from `session` (blank is unset) — an earlier run's `control.session`, to continue that agent conversation while the supervisor starts fresh |
| `idle_compact` | per-side token thresholds — `agent_above_tokens`, `supervisor_above_tokens`, each a positive count — above which `onejudge compact`, or a host's `Plan::idle_compaction`, compacts that side while it is idle ([idle-compact.md](idle-compact.md)); absent compacts nothing |
| `evals` | optional criteria to score the finished transcript: each has a `criterion`, a `kind` (`boolean` / `numeric`), and — for numeric — a `scale: [min, max]` |
| `assessment` | optional prompt for one free-text judgement over the finished transcript and its tool actions |

There is no `harness` / `model` / `judge_model` key: harness and model selection
moved into oneharness's own config files (`oneharness.toml` for the worker,
`provider.judge_config` — default `oneharness.judge.toml` — for the judge side).
With `judge_config` unset and no `oneharness.judge.toml` in the working
directory, the judge side runs under oneharness's own discovery (the user file,
then the project file) behind onejudge's read-only defaults — which replaces
what was an error in 0.15.0, where the missing default file was passed anyway and
oneharness refused it. When the default file exists it is passed exactly as
before.

**`provider.worker_config`** pins the worker side the way `judge_config` pins the
judge side: set, every worker turn runs under exactly that file, taken as given
(not rebased onto the config file's directory), and nothing is discovered from
the worktree — no user file and no project `oneharness.toml`, so an unrelated
repository's config can neither join the worker's routing nor refuse its turn.
The harness still runs in the worktree. It is valid only on the `kind:
oneharness` provider that runs the worker side — the top-level provider or a
`split`'s `skill:` — and refused like any misplaced key under `command`,
`llmlint`, a top-level `split`, or a judge entry. Unset, the worker side keeps
oneharness's discovery: the user file, then the project file above it.

History follows the same config layering on both sides: onejudge layers
`history = true` first, then the side's explicit config (`worker_config` or
`judge_config`) or discovered files. A side that sets `history = false` writes
no history and emits no `Observation::HistoryBegun`. When the config says
nothing, history stays on.

The judge's **permission mode** is its config's too: an evaluator call layers
onejudge's defaults (`mode = "read-only"`) *under* `judge_config`, so a `mode` set
there — or `ONEHARNESS_MODE` — decides whether the judge can run a shell, and
the report records the mode and the layer that set it. `instructions` appends
text to that judge's prompts, and `events` (default: on for a writable mode)
records its tool events on its decision and as `judge_tool` lines under
`--stream`. A `split` with more than one judge refuses a writable one unless it
sets `allow_writable_judges: true`. [judges.md](judges.md#posture-what-a-judge-may-do)
is the contract.

The config is validated strictly at the boundary (`deny_unknown_fields`): a typo'd
key, a missing task, a provider field that does not belong to the chosen `kind`
(e.g. `bin`, `judge_config` or `worker_config` under `kind: command`), a
`worker_config` on a judge entry, a `label` outside a judge
entry or one that is malformed or repeated, a panel of several judges with a
writable one and no `allow_writable_judges`, `judge:` beside `judges:` or an empty
`judges:`, `kind: llmlint` anywhere but a judge entry, a numeric eval or an
`assessment` with no judge that can answer it, or an inverted numeric scale is a
loud, actionable error — never a silent default. An `llmlint` judge's executable
is probed when the run is built, so an absent one — or one older than llmlint
0.4.3, the first release taking `--label` — is a config error (exit 2) before any
turn.

## Required skills

`required_skills: [<name>, …]` (or a repeated `--require-skill <NAME>`, which
replaces the file's list when any is given; there is no environment variable)
names skills the **repository** keeps that this conversation's worker must use.
Empty, the default, changes nothing: every prompt is byte for byte what it was.

- **Resolution.** When the run starts, before the worker's first turn, each name
  is located from the worktree — the skill's working directory, where the worker
  runs — with oneharness's own lookup: `.agents/skills/<name>/SKILL.md`, then
  `.claude/skills/<name>/SKILL.md`, in that directory and in each one above it up
  to the repository root (the nearest ancestor holding `.git`; the worktree alone
  when there is none). A name listed twice is required once.
- **Refusals, each a config error (exit 2) before any turn runs.** A skill that
  is not found, naming the skill and every path searched; a name that breaks the
  Agent Skills rule (1 to 64 characters of `a-z` and `0-9`, single hyphens only
  between them) or a `SKILL.md` that cannot be read as text; and required skills
  on a provider whose **worker side** is not `kind: oneharness` — a `command`
  provider, an `llmlint` provider, or a `split` whose `skill:` side is either —
  because only oneharness delivers a skill and reports that it did.
- **The worker.** Every worker turn passes the skills to oneharness
  (`oneharness run --require-skill`, or the same request in process), which
  delivers each `SKILL.md` into the harness's context. After each turn the
  candidate that ran must report a delivery record for every required skill; a
  turn that reports none fails the run with a provider error naming the skill.
- **The judge.** Every judge-side call — the per-turn supervisor, the final
  completion judgment, a `--judge-only` run and the assessment — tells the judge
  each skill's name, its absolute `SKILL.md` path and sha256, and the delivery
  recorded on each worker turn so far, and tells it to read each `SKILL.md`
  before ruling. The completion criterion gains one clause: the worker followed
  each listed required skill wherever its instructions apply to the work it did.
  With no `done_when`, that clause is added to "The original task is complete."
  and is judged at the end like a configured criterion. How it arrives depends
  on the judge's kind, including each judge of a `split`:

  | judge `kind` | the skill list and instruction | the clause |
  |--------------|--------------------------------|------------|
  | `oneharness` | one `REQUIRED SKILLS` section in every prompt | in the criterion the prompt states |
  | `command` | a `required_skills` member on every `supervisor`, `judge` and `assess` frame ([protocol.md](protocol.md#required-skills-v9), protocol v9) | in the frame's `done_when` / `criterion` |
  | `llmlint` | not told | not told |

  An `llmlint` judge is the limit: it has no prompt and is handed no criterion —
  its verdict is one `llmlint lint` run over the tree, by its own rules — so
  nothing it is given can carry the skills, and it does not rule on whether the
  worker followed them. A run that requires skills is not refused for holding
  one; give the panel an `oneharness` or `command` judge to hold the worker to
  them.
- **The report** records each skill under `required_skills`
  ([contract.md](contract.md)).

This is not `skill:`, and not a split provider's `skill:` side; both are exactly
as they were, and all three may be set together:

| key | what it names | who is told |
|-----|---------------|-------------|
| `required_skills` | repository skills by **name**, found under `.agents/skills` / `.claude/skills`; oneharness delivers each beside whatever system prompt the worker has | the worker, and the judge side |
| `skill` | one skill **directory**, whose `SKILL.md` body *is* the worker's system prompt and whose directory is the worktree | the worker only |
| `provider.skill` (under `kind: split`) | the **backend** that runs the worker's turns — a provider, not a skill | — |

## Providers

The CLI can build any of onejudge's backends from `provider.kind`. Every model
call goes through oneharness:

- **`oneharness`** (default) — shell out to the `oneharness` CLI (0.41.0+) to drive
  a real harness (Claude Code, Codex, …). The worker side uses `worker_config`
  when set, else the discovered `oneharness.toml`; the judge side uses
  `judge_config` (`--config`). Set
  `stream: true` when that binary publishes its worker turn as the
  [streamed protocol](streaming.md), and `control: true` to open the out-of-band
  [turn-control socket](control.md) an `oneharness interrupt` can redirect the
  worker turn through. See [live-tier.md](live-tier.md).

  `mock_harness: [<id>, …]` runs those harness ids against **oneharness's own
  deterministic `MOCK_*` responder** instead of a paid model — the free way to
  prove a real multi-turn, multi-identity chain, since everything but the model is
  the real oneharness. It applies to both sides of the conversation, so each id
  must be one that side's config selects (`kind: split` when they differ), and it
  makes the run **spawn** `bin`: the responder is oneharness's own binary
  re-executed, which an in-process run has none of
  ([oneharness-library.md](oneharness-library.md)). Script it with the `MOCK_*`
  variables in the environment the run inherits.
- **`command`** — a custom backend speaking the [JSON-lines protocol](protocol.md).
- **`llmlint`** — a **judge entry only**: one `llmlint lint` run over the worker's
  tree per decision, met at the process boundary (no llmlint crate is linked;
  `llmlint` must be installed). Failing rules send the worker llmlint's own
  report as its next turn; a clean run passes it; a run that could not complete
  is an error, never a verdict. `bin` (default `llmlint`), `config` (`-c`),
  `diff_base` (`--diff --diff-base`, the host's own comparison base — onejudge
  detects none) and `args`. Every run is labelled `session=<--session>`,
  `judge=<label>` and `turn=<n>`, and its decision records those `labels` and
  the llmlint `run_id`, which the text output prints as `llmlint history
  <run_id>`. Refused as the top-level provider, under `skill:`,
  and as `--provider`; left out of numeric evals and assessments.
  [judges.md](judges.md#the-llmlint-judge) is the contract.
- **`split`** — compose a skill-runner with a separate judge side (e.g. drive
  the worker on one harness, judge on another). The judge side is a **list of
  judges** — `judges:` — every one run concurrently against each worker turn and
  combined into one attributed answer, each judge's decision recorded on the
  report's `judge_decisions` and printed under its turn in the text format;
  `judge:` is the one-element shorthand. [judges.md](judges.md) is the contract.
