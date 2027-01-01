//! `onejudge-fake-harness` — a deterministic stand-in for a **harness** CLI, so
//! the in-process seam can be driven end to end without a paid model call.
//!
//! The other double, `onejudge-fake-oneharness`, stands in for `oneharness`
//! itself: it is what a provider **spawns**. Since a turn now runs through
//! `oneharness_core::io::run::run`, there is no `oneharness` process to replace —
//! the engine is real and linked in. What is left to fake is the thing oneharness
//! spawns, which is a harness CLI, and that is this binary. Faking one level
//! further down means the whole of oneharness (harness selection, argv
//! construction, event normalization, streaming, cancellation, teardown) is the
//! *real* code under test, and only the model is faked — the same discipline as
//! the other double, one layer deeper.
//!
//! **It is reached the way a deployment pins a binary**, not through a test hook:
//! an `oneharness.toml` with `[harness.claude-code] bin = "<this binary>"`. That
//! is ordinary oneharness config, so the seam the e2e suite drives is one a real
//! caller can drive too.
//!
//! It models two harnesses, selected by the argv oneharness builds — never by a
//! flag of its own, so which one it is playing is decided by the same registry
//! entry a real run would be decided by:
//!
//! * **claude-code** — `-p <prompt> … --output-format <json|stream-json>`. The
//!   requested format is honoured, because that is the whole of what oneharness
//!   parses back: a single `result` document for `json`, and the Anthropic
//!   content-block NDJSON that oneharness normalizes into `events` for
//!   `stream-json`. Under `--control` the prompt arrives as a JSON frame on
//!   stdin (`--input-format stream-json`) instead of positionally.
//! * **opencode** — `run --format json <system>\n\n<prompt>`, answering with the
//!   line-delimited `part` events oneharness reconstructs its text from. It is
//!   here for one reason: its control mechanism drives the turn over its own HTTP
//!   protocol and implements no resume request, which is the case oneharness
//!   0.12 refuses a named session's *continuation* on.
//! * **codex** — `exec … --json <prompt>`, answering with the `thread.started` /
//!   `agent_message` JSONL oneharness reads its text from. It is here so a journey
//!   can copy this binary onto `PATH` as `codex` and record the argv the linked
//!   engine starts Codex with (its plugins default is decided there). Under
//!   `--control` the engine runs the turn on a shared `app-server --listen`
//!   instead, which this binary also plays (`support/codex_app_server.rs`, with
//!   markers of its own), after answering the `--version` probe that keys it.
//!
//! `ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER` scripts a judge-side turn (one whose prompt
//! carries the evidence contract) from the environment — so each judge of a panel
//! answers differently by its own oneharness config's variant `env`, where a prompt
//! marker would reach every judge alike: `pass` completes a supervisor decision and
//! passes a boolean verdict; `pass:WORDS` does the same in words of its own, a
//! distinct suffix per shape (`-completion`, `-verdict`, `-score`,
//! `-assessment`); `fail:FINDING` answers `completion:false` with
//! `FINDING` as its message and fails a boolean verdict with it as the reason;
//! `raw:TEXT` answers every judge-side turn with `TEXT` as it stands;
//! `script:PATH` answers each judge-side turn with the next line of the file at
//! `PATH`, taking it off the file, so one journey scripts a whole conversation's
//! judge side ask by ask, and a turn past the last line fails; and
//! `silent` writes nothing and waits to be reaped — a judge that never answers,
//! which the judge's oneharness `timeout` turns into a failed turn. Worker turns
//! ignore it. `ONEJUDGE_FAKE_HARNESS_PROMPT_LOG` names a file every invocation
//! appends `{"side":"worker"|"judge","prompt":…,"cwd":…}` to, so a journey asserts
//! what a party was handed and the directory it ran in — and that a party was
//! never invoked at all. Each line also carries `"handed"`, the prompt text alone,
//! and `"images"`, every image the turn's stdin frame carried, in order, as
//! `{"label":…,"media_type":…,"data":…}` (`label` the text block right before the
//! image, `null` without one; `data` its base64); and `"env"`: the variables
//! `ONEJUDGE_FAKE_HARNESS_LOG_ENV` names (comma-separated) as this harness was
//! started with them, so a journey asserts the environment oneharness gave it.
//!
//! `ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS=1` files each claude-code turn where
//! Claude Code files its conversations, under a token of its own, so `oneharness
//! session context` reads a size (`ONEJUDGE_FAKE_HARNESS_CONTEXT_TOKENS`) and
//! `oneharness compact` forks it through `/compact` — refused or held open on
//! `ONEJUDGE_FAKE_HARNESS_COMPACT`, and logged to
//! `ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG`; see `support/conversation.rs`.
//!
//! `ONEJUDGE_FAKE_HARNESS_QUOTA=1` makes a configured candidate emit a refusal
//! message and then report a quota failure, so a real fallback chain is observable.
//!
//! # Markers
//!
//! Behaviour is steered by `[[marker:arg]]` tokens in the prompt (which for this
//! harness is the `-p` positional), matching the convention the other doubles use:
//!
//! * `[[reply:TEXT]]` — the final assistant text. Defaults to `ok`.
//! * `[[event:CMD]]` — emit one `Bash` tool call for `CMD`. Repeatable, and
//!   emitted in order, so a streamed run has more than one event to observe.
//! * `[[say:TEXT]]` / `[[think:TEXT]]` — emit a `text` / `thinking` content
//!   block, which oneharness normalizes into the worker's own `message` /
//!   `reasoning` event. Repeatable, and interleaved with `[[event:…]]` in the
//!   order the markers appear.
//! * `[[shell:CMD]]` (streamed) — really run `CMD` in the turn's directory with
//!   the platform's shell, between a `Bash` tool call for it and the
//!   `tool_result` carrying its output. Repeatable, in order with `[[event:…]]`.
//! * `[[await-snapshot]]` (worker turns) — before any activity, wait until
//!   oneharness has read the directory as the turn found it, which it does beside
//!   the turn: a `[[shell:…]]` change made sooner would be part of what it found.
//!   The journey gives the run a temporary directory of its own, where
//!   oneharness keeps that reading.
//! * `[[stream-wait:PATH]]` — after the events, block until `PATH` exists. A
//!   consumer that only saw the events when the turn *ended* would never create
//!   it, so this is what makes incremental delivery provable rather than assumed.
//! * `[[descendant:PATH]]` — spawn a child process that publishes `<pid> <port>`
//!   to `PATH` and then idles, and go **silent forever** afterwards. That is a
//!   real harness with work in flight and nothing more to say: the only thing that
//!   can reap it is oneharness terminating the tree it owns, which is what a
//!   cancelled run must do.
//! * `[[echo-resume]]` — reply with the **native session token this run was
//!   resumed on** (`--resume` for claude-code, `--session` for opencode), or
//!   `none` when the run opened a fresh conversation. A caller-owned handle that
//!   silently started over and one that genuinely continued are otherwise the
//!   same successful turn, and telling them apart is the whole point of the
//!   session-and-control journeys.
//! * `[[artifact-evaluator:PATH]]` — on a judge-side turn (one whose prompt
//!   carries the evidence contract), append everything the turn was told to
//!   `PATH`, followed by `=== end of prompt ===`, and answer in that turn's shape:
//!   a completed supervisor decision, a passing boolean or top numeric verdict,
//!   or assessment prose. A worker turn is left to the other markers. It refuses
//!   to answer unless the read-only tool allowlist is exactly today's, so a run
//!   naming artifacts cannot have widened it. `[[artifact-supervisor-turns:N]]`
//!   makes the supervisor continue until it has been asked `N` times (default 1),
//!   so a journey gets more than one judge-side turn to compare. Under
//!   `ONEJUDGE_FAKE_HARNESS_WHO` the asks are counted per `who`, so each judge of
//!   a panel sharing one persona counts its own.
//! * `[[record-harness:PATH]]` — append one JSON line per invocation to `PATH`:
//!   `{"argv": [...], "stdin": "..."}`, exactly what oneharness spawned this
//!   harness with, plus `"system_file": "..."` — the contents of the file
//!   `--append-system-prompt-file` names — when it passed one. It is how a journey holds the *harness* argv and the prompt a
//!   judge was handed to a recorded baseline, on either seam.
//! * `[[evaluate]]` — on a judge-side turn (one whose prompt carries the evidence
//!   contract, the same in every posture), answer in that turn's shape — a completed
//!   supervisor decision, a passing boolean or top numeric verdict, or assessment
//!   prose — whatever tools the turn was granted. A worker turn is left alone.
//! * `[[judge-event:CMD]]` — on a judge-side turn that asked for events, emit one
//!   `Bash` tool call for `CMD` and its result, in order. Repeatable. Worker turns
//!   ignore it, which is what lets one task text script both parties.
//! * `[[worker-dwell:MS:PATH]]` (worker turns) and `[[judge-dwell:MS:PATH]]`
//!   (judge-side turns) — after the turn's events, touch `PATH` and hold the turn
//!   open for `MS` milliseconds, or until `PATH.release` exists, so a note can be
//!   sent while that party's turn is live. A turn that finds `PATH` already there
//!   does not hold: the first turn held, and the ones after it run straight through.
//!   On a controlled turn the hold watches stdin, and oneharness's interrupt frame
//!   **aborts** it: the turn answers an empty `result` at once, reads the
//!   replacement prompt oneharness writes next, and answers that turn instead.
//! * `[[worker-pulse:PATH]]` (worker turns, streamed) — while the first turn is
//!   held by `[[worker-dwell:…]]`, emit one `Bash` tool call (`pulse K`) and its
//!   result each time `PATH.K` appears (`K` = 1, 2, …, in order): activity a
//!   journey triggers at a moment of its choosing, inside one live turn.
//! * `[[worker-log:PATH]]` / `[[judge-log:PATH]]` — append one JSON line per
//!   happening of that party's turns to `PATH`: `{"event":"prompt","text":…}` for
//!   every prompt it is handed (the replacement turn's too), `{"event":"aborted"}`
//!   when an interrupt cut a held turn short, `{"event":"finished"}` when a held
//!   turn ran its hold out.
//! * `[[redirect-reply:TEXT]]` — the replacement turn's answer, in place of the
//!   ordinary reply. `[[decide-on-redirect]]` on a judge-side turn answers the
//!   replacement turn with a `completion:false` decision that names the first
//!   numbered criterion (`1. …`) the replacement prompt carried — so a decision
//!   taken *on* the correction is distinguishable from one taken without it.
//! * `[[redirect-event:K:CMD]]` (worker turns, streamed) — on the `K`th
//!   replacement turn (1-based), emit one `Bash` tool call for `CMD` before
//!   anything else. Repeatable.
//! * `[[redirect-dwell:K:MS:PATH]]` (worker turns) — after the `K`th replacement
//!   turn's events, hold it as `[[worker-dwell:…]]` holds the first, so a further
//!   interrupt opens replacement turn `K+1` in the same run. Together with
//!   `[[redirect-event:…]]` it scripts one call redirected any number of times,
//!   with tool events observed between the redirects.
//! * `[[linger-after-result:MS:PATH]]` — on a worker turn, after the final
//!   `result`, touch `PATH` and stay alive for `MS` milliseconds or until
//!   `PATH.release` exists: a run whose turn has ended and whose control socket is
//!   still listening. Skipped when `PATH` already exists.
//! * `[[report-env:NAME,NAME,…]]` — reply `NAME=<value>` for each variable, in
//!   order and space-separated, `unset` for one this process was not given: what
//!   the oneharness config it ran under put in a variant's environment.
//! * `[[tool-output:TEXT]]` (worker turns, streamed) — answer every
//!   `[[event:…]]` tool call with a `tool_result` carrying `TEXT`, so a journey
//!   has a tool's output to look for as well as its arguments.
//! * `[[raw-stdout:TEXT]]` / `[[raw-stderr:TEXT]]` (worker turns) — write `TEXT`
//!   as one raw line on that stream before the turn's result: what a harness
//!   prints that is no part of its answer. `ONEJUDGE_FAKE_HARNESS_RAW_STDOUT` /
//!   `ONEJUDGE_FAKE_HARNESS_RAW_STDERR` do the same for every turn of a process
//!   given them, which is how a judge side's child is scripted.
//! * `[[worker-copy:SRC|DEST]]` (worker turns) — copy the file `SRC` to `DEST`
//!   under the directory the turn runs in, as an agent writing a file would.
//!   Repeatable. `[[worker-commit:PATH]]`, applied after every copy, commits `PATH`
//!   to that directory's Git repository.
//! * `[[die:CODE:WORDS]]` (worker turns) — print `WORDS` on stderr and exit
//!   `CODE` without a result: a harness that failed in its own words.
//!
//! **A sealed turn's billing handshake is answered.** Under a confidentiality
//! domain that declares its billing, oneharness sends Claude Code's `initialize`
//! control request before the prompt and starts the turn only on an account
//! that satisfies the domain. This double answers it as an API-key account, or
//! — under `ONEJUDGE_FAKE_HARNESS_ACCOUNT=subscription` — as a subscription
//! login, which an `api-key` domain refuses before the prompt leaves.
//! `ONEJUDGE_FAKE_HARNESS_START_LOG` names a file each turn-taking invocation
//! appends `{"event":"started","identity":…}` to the moment it starts, and
//! `{"event":"billing-handshake","identity":…,"account":…}` when it answers the
//! handshake, `identity` being `ONEJUDGE_FAKE_HARNESS_IDENTITY` as the variant
//! that started it set it — so a journey counts the candidates of a chain that
//! were ever started, whether or not a prompt reached them.
//!
//! **A harness that leaves a process behind.** `ONEJUDGE_FAKE_HARNESS_ORPHAN`
//! names a directory: every turn-taking invocation given it spawns the idle
//! descendant `[[descendant:…]]` spawns, publishing `<pid> <port>` to
//! `DIR/<this harness's pid>`, and then takes its turn as it would have —
//! answering, or dying under `[[die:…]]`. Nothing this harness does ends that
//! descendant, so only the teardown of the tree oneharness owns can: a journey
//! reads from its port whether a turn that ended, normally or not, left a process
//! running.

use std::io::Write as _;
use std::path::Path;

use oneharness_core::domain::report::OutputFormat;
use std::time::{Duration, Instant};

/// Shared with the other doubles, because the detached children that must stay
/// out of the coverage merge are spawned from more than one binary.
#[path = "support/coverage.rs"]
mod coverage;

use coverage::{detached_profile, publish_profile};

/// Filed conversations, their context sizes and `/compact`; see its module docs.
#[path = "support/conversation.rs"]
mod conversation;

/// The shared `codex app-server --listen` a controlled Codex turn runs on.
#[cfg(unix)]
#[path = "support/codex_app_server.rs"]
mod codex_app_server;

/// How long a marker that waits for the world is given before failing loudly.
/// Generous against a loaded CI box, and far short of a test-runner timeout, so a
/// build that broke incremental delivery reports *why* instead of hanging.
const WAIT_LIMIT: Duration = Duration::from_secs(20);

/// How long the silent arm idles before giving up on its own.
///
/// It exists only so a bug in the *test* cannot leak this process onto a runner
/// forever; the case it models is a harness that never returns, and a cancelled
/// run is expected to reap it long before this.
const SILENT_LIMIT: Duration = Duration::from_secs(60);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The re-exec of this binary as the idle descendant: publish the handle the
    // test reads and then answer until something reaps us.
    if args.first().map(String::as_str) == Some("--descendant") {
        let Some(handle) = args.get(1) else {
            fail("--descendant needs a handle path");
        };
        descendant(handle);
        return;
    }
    // `--version`, the one invocation that carries no prompt, answered in the
    // shape of the harness this binary was started as. `codex --version` is what
    // the linked engine asks before keying a shared app-server; `claude
    // --version` is what it asks before a sealed turn, which it ends `sandbox`
    // unless the release is one whose sandbox holds the file tools (2.1.314+).
    if args == ["--version"] {
        emit(if invoked_as_codex() {
            "codex-cli 0.0.0-onejudge-fake"
        } else {
            "2.1.337 (Claude Code; onejudge fake)"
        });
        return;
    }
    // `codex app-server … --listen unix://PATH`: the shared server a controlled
    // Codex turn runs on. Its turns' prompts arrive over its socket, not here.
    #[cfg(unix)]
    if args.first().map(String::as_str) == Some("app-server")
        && args.iter().any(|arg| arg == "--listen")
    {
        codex_app_server::run(&args, WAIT_LIMIT);
    }
    // `claude -p /compact --resume <token> --fork-session …`: the compaction
    // `oneharness compact` drives, which is no turn and carries no markers.
    if conversation::is_compaction(&args) {
        std::process::exit(conversation::compact(&args, emit));
    }
    log_start(&serde_json::json!({"event": "started"}));
    let (prompt, stdin) = steering(&args);
    if let Some(path) = marker(&prompt, "record-harness") {
        record_invocation(&path, &args, &stdin, system_file(&args).as_deref());
    }
    let evaluator = prompt.contains(onejudge::EVIDENCE_PROMPT_MARKER);
    if let Some(path) = std::env::var("ONEJUDGE_FAKE_HARNESS_PROMPT_LOG")
        .ok()
        .filter(|path| !path.is_empty())
    {
        let side = if evaluator { "judge" } else { "worker" };
        // The directory oneharness started this harness in, so a journey can
        // hold a party to the worktree it was meant to read.
        let cwd = std::env::current_dir()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default();
        // The variables `ONEJUDGE_FAKE_HARNESS_LOG_ENV` names (comma-separated),
        // as this harness was started with them: `null` for one it was not given.
        let env: serde_json::Map<String, serde_json::Value> =
            std::env::var("ONEJUDGE_FAKE_HARNESS_LOG_ENV")
                .unwrap_or_default()
                .split(',')
                .filter(|name| !name.is_empty())
                .map(|name| {
                    (
                        name.to_string(),
                        serde_json::json!(std::env::var(name).ok()),
                    )
                })
                .collect();
        log_event(
            &path,
            &serde_json::json!({
                "side": side,
                "prompt": prompt,
                "handed": handed(&args, &stdin),
                "images": frame_images(&stdin),
                "cwd": cwd,
                "env": env,
            }),
        );
    }
    if let Some(dir) = std::env::var_os("ONEJUDGE_FAKE_HARNESS_ORPHAN").filter(|d| !d.is_empty()) {
        let handle = Path::new(&dir).join(std::process::id().to_string());
        spawn_descendant(&handle.display().to_string());
    }
    let scripted = if evaluator {
        scripted_judge_answer(&prompt)
    } else {
        change_worktree(&prompt);
        None
    };
    let invoked = invocation(&args);
    let stream = matches!(invoked, Invocation::ClaudeCode { stream: true });
    let opencode = matches!(invoked, Invocation::OpenCode);
    let codex = matches!(invoked, Invocation::Codex);
    // Only a claude-code turn is filed: that is the store `session context` and
    // `/compact` read.
    let filed = if matches!(invoked, Invocation::ClaudeCode { .. }) {
        conversation::Conversation::open(&args).unwrap_or_else(|e| fail(&e))
    } else {
        None
    };
    let session_id = filed
        .as_ref()
        .map_or("fake-harness-session", |filed| filed.token.as_str());

    if std::env::var_os("ONEJUDGE_FAKE_HARNESS_QUOTA").is_some() {
        if stream {
            emit(
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Rate limit reached: quota exhausted"}],"usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#,
            );
        }
        emit(
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"Rate limit reached: quota exhausted","session_id":"quota-session"}"#,
        );
        eprintln!("Rate limit reached: quota exhausted");
        std::process::exit(1);
    }

    let mut reply = scripted
        .or_else(|| restrictive_evaluator_reply(&prompt, &args))
        .or_else(|| artifact_evaluator_reply(&prompt, &args))
        .or_else(|| evaluated_reply(&prompt, evaluator))
        .or_else(|| marker(&prompt, "reply"))
        .unwrap_or_else(|| "ok".to_string());
    if prompt.contains("[[echo-resume]]") {
        reply = resumed_on(&args).unwrap_or_else(|| "none".to_string());
    }
    if let Some(names) = marker(&prompt, "report-env") {
        reply = names
            .split(',')
            .map(|name| {
                let value = std::env::var(name).unwrap_or_else(|_| "unset".to_string());
                format!("{name}={value}")
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    // A judge-side turn plays only its own script: the worker's `[[event:…]]`
    // markers reach it inlined in the transcript it is judging.
    let events = if evaluator {
        Vec::new()
    } else {
        activity(&prompt)
    };
    let judge_events = if evaluator {
        markers(&prompt, "judge-event")
    } else {
        Vec::new()
    };

    if opencode {
        // OpenCode's `run --format json` answers with one JSON event per line; the
        // visible answer is the `text` parts, and `sessionID` is the handle
        // oneharness stores for `--session`. Tool parts are not modelled: the
        // journeys that need events drive the claude-code shape below.
        emit(&format!(
            r#"{{"type":"text","sessionID":"fake-opencode-session","part":{{"type":"text","text":{}}}}}"#,
            json_string(&reply)
        ));
        return;
    }

    if codex {
        // `codex exec --json`: the thread handle first, then the final
        // `agent_message` item, which is the turn's text. Tool items are not
        // modelled: the journeys that need events drive the claude-code shape.
        emit(r#"{"type":"thread.started","thread_id":"fake-codex-thread"}"#);
        emit(&format!(
            r#"{{"type":"item.completed","item":{{"id":"item_0","type":"agent_message","text":{}}}}}"#,
            json_string(&reply)
        ));
        emit(
            r#"{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":1}}"#,
        );
        return;
    }

    // Spawned *before* the first event, and blocking until it has published: the
    // consumer's cancel is triggered by an event, so a descendant spawned after
    // one could be reaped before it ever existed — which would pass the
    // cancellation journey without proving anything.
    let descendant = marker(&prompt, "descendant");
    if let Some(handle) = &descendant {
        spawn_descendant(handle);
    }

    if stream {
        for (index, command) in judge_events.iter().enumerate() {
            emit(&format!(
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"j{index}","name":"Bash","input":{{"command":{}}}}}]}}}}"#,
                json_string(command)
            ));
            emit(&format!(
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"j{index}","content":"ran"}}]}}}}"#
            ));
        }
        if !evaluator && prompt.contains("[[await-snapshot]]") {
            await_snapshot();
        }
        let mut calls = 0;
        for (kind, text) in &events {
            let block = match kind {
                Activity::Say => format!(r#"{{"type":"text","text":{}}}"#, json_string(text)),
                Activity::Think => {
                    format!(r#"{{"type":"thinking","thinking":{}}}"#, json_string(text))
                }
                Activity::Event | Activity::Shell => {
                    let block = format!(
                        r#"{{"type":"tool_use","id":"t{calls}","name":"Bash","input":{{"command":{}}}}}"#,
                        json_string(text)
                    );
                    calls += 1;
                    block
                }
            };
            emit(&format!(
                r#"{{"type":"assistant","message":{{"content":[{block}]}}}}"#
            ));
            let output = match kind {
                Activity::Event => marker(&prompt, "tool-output"),
                Activity::Shell => Some(run_shell(text)),
                Activity::Say | Activity::Think => None,
            };
            if let Some(output) = output {
                emit(&format!(
                    r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t{}","content":{}}}]}}}}"#,
                    calls - 1,
                    json_string(&output)
                ));
            }
        }
    }

    // What a harness prints that is no part of its answer, and a harness that
    // fails in its own words.
    let scripted_raw = |name: &str, variable: &str| {
        let mut lines: Vec<String> = std::env::var(variable).ok().into_iter().collect();
        if !evaluator {
            lines.extend(marker(&prompt, name));
        }
        lines
    };
    for line in scripted_raw("raw-stdout", "ONEJUDGE_FAKE_HARNESS_RAW_STDOUT") {
        emit(&line);
    }
    for line in scripted_raw("raw-stderr", "ONEJUDGE_FAKE_HARNESS_RAW_STDERR") {
        raw_stderr(&line);
    }
    if let Some(spec) = marker(&prompt, "die").filter(|_| !evaluator) {
        let (code, words) = spec.split_once(':').unwrap_or((spec.as_str(), ""));
        raw_stderr(words);
        std::process::exit(code.parse().unwrap_or(1));
    }

    if descendant.is_some() {
        // Silent from here: no further write, so nothing this process does can
        // end the turn. Only oneharness tearing the tree down can.
        idle(SILENT_LIMIT);
        return;
    }

    if let Some(path) = marker(&prompt, "stream-wait") {
        wait_for(Path::new(&path));
    }

    let party = if evaluator { "judge" } else { "worker" };
    let log = marker(&prompt, &format!("{party}-log"));
    if let Some(log) = &log {
        log_event(
            log,
            &serde_json::json!({"event": "prompt", "text": handed(&args, &stdin)}),
        );
    }
    let controlled = args
        .windows(2)
        .any(|w| w[0] == "--input-format" && w[1] == "stream-json");
    if let Some(spec) = marker(&prompt, &format!("{party}-dwell")) {
        let pulse = marker(&prompt, &format!("{party}-pulse"))
            .filter(|_| stream)
            .map(std::path::PathBuf::from);
        let mut aborted = hold(&spec, controlled, log.as_deref(), pulse.as_deref());
        let mut replaced = 0;
        while let Some(replacement) = aborted.take() {
            // The aborted turn ends first — oneharness writes the replacement
            // prompt only once it sees this — and then the replacement turn runs.
            emit(&format!(
                r#"{{"type":"result","subtype":"success","is_error":false,"result":"","session_id":{}}}"#,
                json_string(session_id)
            ));
            let Some(next) = replacement.recv_timeout(WAIT_LIMIT).ok() else {
                // The redirect was taken back: nothing replaces the turn.
                return;
            };
            replaced += 1;
            // `lines()` drops the newline the frame was written with.
            check_control_frame(&format!("{next}\n"));
            let text = frame_text(&next);
            if let Some(log) = &log {
                log_event(log, &serde_json::json!({"event": "prompt", "text": text}));
            }
            reply = if evaluator && prompt.contains("[[decide-on-redirect]]") {
                decided_on(&text)
            } else {
                marker(&prompt, "redirect-reply").unwrap_or(reply)
            };
            if evaluator {
                break;
            }
            let step = |name: &str| -> Vec<String> {
                let prefix = format!("{replaced}:");
                markers(&prompt, name)
                    .into_iter()
                    .filter_map(|m| m.strip_prefix(&prefix).map(String::from))
                    .collect()
            };
            if stream {
                for (call, command) in step("redirect-event").iter().enumerate() {
                    emit(&format!(
                        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"r{replaced}t{call}","name":"Bash","input":{{"command":{}}}}}]}}}}"#,
                        json_string(command)
                    ));
                }
            }
            if let Some(spec) = step("redirect-dwell").first() {
                aborted = hold_on(spec, Some(replacement), log.as_deref(), None);
            }
        }
    }

    if let Some(filed) = &filed {
        filed
            .file_turn(party, &handed(&args, &stdin), &reply)
            .unwrap_or_else(|e| fail(&e));
    }
    let terminal = format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"result":{},"session_id":{}}}"#,
        json_string(&reply),
        json_string(session_id)
    );
    emit(&terminal);

    if !evaluator {
        if let Some(spec) = marker(&prompt, "linger-after-result") {
            let (millis, path) = dwell_spec(&spec);
            if !path.exists() {
                touch(&path);
                held_until_released(&path, millis);
            }
        }
    }
}

/// Parse a `MS:PATH` hold marker.
fn dwell_spec(spec: &str) -> (u64, std::path::PathBuf) {
    let (millis, path) = spec
        .split_once(':')
        .unwrap_or_else(|| fail("a hold marker is `MS:PATH`"));
    let millis = millis
        .parse()
        .unwrap_or_else(|e| fail(&format!("a hold marker's MS is a number: {e}")));
    (millis, std::path::PathBuf::from(path))
}

fn touch(path: &Path) {
    std::fs::write(path, b"live\n")
        .unwrap_or_else(|e| fail(&format!("could not publish {}: {e}", path.display())));
}

/// `PATH.release`, the file a journey creates to end a hold early.
fn release_of(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".release");
    std::path::PathBuf::from(name)
}

/// Sleep until `millis` pass or `path`'s release file appears.
fn held_until_released(path: &Path, millis: u64) {
    let deadline = Instant::now() + Duration::from_millis(millis);
    let release = release_of(path);
    while Instant::now() < deadline && !release.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Hold the turn open; see `[[worker-dwell:…]]`. Returns the stream the
/// replacement prompt arrives on when an interrupt aborted the hold, and `None`
/// when the hold ran out (or was released) with the turn intact.
fn hold(
    spec: &str,
    controlled: bool,
    log: Option<&str>,
    pulse: Option<&Path>,
) -> Option<std::sync::mpsc::Receiver<String>> {
    if dwell_spec(spec).1.exists() {
        return None;
    }
    // The rest of a controlled turn's stdin — oneharness's interrupt frame and
    // then the replacement prompt — read beside the hold, so the hold can end on
    // it. An uncontrolled turn's stdin carries nothing more.
    let lines = controlled.then(|| {
        let (send, receive) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in std::io::BufRead::lines(std::io::stdin().lock()) {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        receive
    });
    hold_on(spec, lines, log, pulse)
}

/// Hold the turn open reading `lines`, the controlled turn's stdin (already being
/// read when a replacement turn holds again); see [`hold`].
fn hold_on(
    spec: &str,
    lines: Option<std::sync::mpsc::Receiver<String>>,
    log: Option<&str>,
    pulse: Option<&Path>,
) -> Option<std::sync::mpsc::Receiver<String>> {
    let (millis, path) = dwell_spec(spec);
    if path.exists() {
        return None;
    }
    touch(&path);
    let deadline = Instant::now() + Duration::from_millis(millis);
    let release = release_of(&path);
    let mut pulses = 0;
    while Instant::now() < deadline && !release.exists() {
        if let Some(pulse) = pulse {
            let mut next = pulse.as_os_str().to_owned();
            next.push(format!(".{}", pulses + 1));
            if Path::new(&next).exists() {
                pulses += 1;
                emit(&format!(
                    r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"p{pulses}","name":"Bash","input":{{"command":"pulse {pulses}"}}}}]}}}}"#
                ));
                emit(&format!(
                    r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"p{pulses}","content":"ran"}}]}}}}"#
                ));
            }
        }
        let read = lines
            .as_ref()
            .map(|lines| lines.recv_timeout(Duration::from_millis(10)));
        match read {
            Some(Ok(line)) if is_interrupt(&line) => {
                if let Some(log) = log {
                    log_event(log, &serde_json::json!({"event": "aborted"}));
                }
                return lines;
            }
            Some(Ok(other)) => fail(&format!(
                "an unexpected line on a held turn's stdin: {other:?}"
            )),
            Some(Err(std::sync::mpsc::RecvTimeoutError::Timeout)) => {}
            Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected)) => break,
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    if let Some(log) = log {
        log_event(log, &serde_json::json!({"event": "finished"}));
    }
    None
}

/// Whether `line` is oneharness's interrupt frame for Claude Code's stdin.
fn is_interrupt(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line).is_ok_and(|frame| {
        frame.get("type").and_then(serde_json::Value::as_str) == Some("control_request")
            && frame
                .pointer("/request/subtype")
                .and_then(serde_json::Value::as_str)
                == Some("interrupt")
    })
}

/// The prompt a stream-json frame carries: its last text block, which any images
/// and their labels precede.
fn frame_text(line: &str) -> String {
    frame_content(line)
        .last()
        .and_then(|block| block["text"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| fail(&format!("a stdin frame carries no prompt: {line:?}")))
}

/// The content blocks of a stream-json user frame; none for anything else.
fn frame_content(line: &str) -> Vec<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(
            |mut frame| match frame.pointer_mut("/message/content")?.take() {
                serde_json::Value::Array(blocks) => Some(blocks),
                _ => None,
            },
        )
        .unwrap_or_default()
}

/// Every image a stdin frame carries, in order, with the text block right before
/// it as its label; see the module docs.
fn frame_images(stdin: &str) -> Vec<serde_json::Value> {
    let blocks = frame_content(stdin);
    blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| block["type"] == "image")
        .map(|(at, block)| {
            let label = at
                .checked_sub(1)
                .and_then(|before| blocks[before].get("text"));
            serde_json::json!({
                "label": label,
                "media_type": block["source"]["media_type"],
                "data": block["source"]["data"],
            })
        })
        .collect()
}

/// Apply a worker turn's `[[worker-copy:…]]` and `[[worker-commit:…]]` markers.
fn change_worktree(prompt: &str) {
    for copy in markers(prompt, "worker-copy") {
        let (from, to) = copy
            .split_once('|')
            .unwrap_or_else(|| fail("a worker-copy marker is `SRC|DEST`"));
        if let Some(parent) = Path::new(to).parent() {
            std::fs::create_dir_all(parent)
                .unwrap_or_else(|e| fail(&format!("could not create {}: {e}", parent.display())));
        }
        std::fs::copy(from, to)
            .unwrap_or_else(|e| fail(&format!("could not copy {from} to {to}: {e}")));
    }
    for path in markers(prompt, "worker-commit") {
        onejudge_test_doubles::support::git(Path::new("."), &["add", &path]);
        onejudge_test_doubles::support::git(
            Path::new("."),
            &["commit", "-q", "-m", "worker change", "--", &path],
        );
    }
}

/// The prompt this invocation was handed: the control frame's text, the stdin
/// blob, or the `-p` positional.
fn handed(args: &[String], stdin: &str) -> String {
    if args
        .windows(2)
        .any(|w| w[0] == "--input-format" && w[1] == "stream-json")
    {
        return frame_text(stdin);
    }
    if !stdin.is_empty() {
        return stdin.to_string();
    }
    args.windows(2)
        .find(|w| w[0] == "-p")
        .map(|w| w[1].clone())
        .unwrap_or_default()
}

/// A `completion:false` decision naming the first numbered criterion `text`
/// carries; see `[[decide-on-redirect]]`.
fn decided_on(text: &str) -> String {
    let criterion = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("1. "))
        .unwrap_or("no criterion reached this turn");
    serde_json::json!({
        "completion": false,
        "message": format!("Meet the criterion delivered into this turn: {criterion}"),
        "reason": "decided with the correction in hand",
    })
    .to_string()
}

/// A judge-side turn's answer as `ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER` scripts it,
/// in the shape the turn asks for; see the module docs.
fn scripted_judge_answer(prompt: &str) -> Option<String> {
    let answer = std::env::var("ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER")
        .ok()
        .filter(|answer| !answer.is_empty())?;
    if answer == "silent" {
        // A judge that never answers: nothing on stdout, ever, until oneharness's
        // own turn timeout reaps it — bounded so a broken test cannot leak it.
        std::thread::sleep(SILENT_LIMIT);
        fail("the judge never answered, and nothing reaped it");
    }
    // `raw:TEXT` answers every judge-side turn with `TEXT` as it stands — an
    // answer in no documented shape, when `TEXT` is prose.
    if let Some(text) = answer.strip_prefix("raw:") {
        return Some(text.to_string());
    }
    if let Some(path) = answer.strip_prefix("script:") {
        return Some(next_scripted_answer(path));
    }
    let supervisor = prompt.contains("completion supervisor");
    // `pass:WORDS` passes in the judge's own words, each shape's distinct: a
    // journey then knows which of a judge's four answers a string came from.
    if let Some(words) = answer.strip_prefix("pass:") {
        return Some(if supervisor {
            serde_json::json!({"completion": true, "reason": format!("{words}-completion")})
                .to_string()
        } else if prompt.contains("Assessment request:") {
            format!("{words}-assessment")
        } else if prompt.contains("Score how well") {
            serde_json::json!({"value": 10, "reason": format!("{words}-score")}).to_string()
        } else {
            serde_json::json!({"value": true, "reason": format!("{words}-verdict")}).to_string()
        });
    }
    let finding = match answer.as_str() {
        "pass" => None,
        _ => match answer.strip_prefix("fail:") {
            Some(finding) => Some(finding.to_string()),
            None => fail(&format!(
                "ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER is `{answer}`, not `pass`, `pass:WORDS`, `fail:FINDING`, `raw:TEXT`, `script:PATH` or `silent`"
            )),
        },
    };
    Some(match (supervisor, finding) {
        (true, None) => r#"{"completion":true,"reason":"the material meets the bar"}"#.into(),
        (true, Some(finding)) => serde_json::json!({
            "completion": false,
            "message": finding,
            "reason": finding,
        })
        .to_string(),
        (false, None) if prompt.contains("Assessment request:") => "no follow-up".into(),
        (false, None) if prompt.contains("Score how well") => {
            r#"{"value":10,"reason":"the material meets the bar"}"#.into()
        }
        (false, None) => r#"{"value":true,"reason":"the material meets the bar"}"#.into(),
        (false, Some(finding)) => {
            serde_json::json!({"value": false, "reason": finding}).to_string()
        }
    })
}

/// Take the next line off the answer script at `path`.
fn next_scripted_answer(path: &str) -> String {
    let script = std::fs::read_to_string(path)
        .unwrap_or_else(|e| fail(&format!("could not read the answer script {path}: {e}")));
    let Some((answer, rest)) = script.split_once('\n') else {
        fail(&format!("the answer script {path} has no answer left"));
    };
    std::fs::write(path, rest)
        .unwrap_or_else(|e| fail(&format!("could not advance the answer script {path}: {e}")));
    answer.to_string()
}

/// Append one JSON line to a turn log, in one write.
fn log_event(path: &str, event: &serde_json::Value) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap_or_else(|e| fail(&format!("could not open the turn log {path}: {e}")));
    file.write_all(format!("{event}\n").as_bytes())
        .unwrap_or_else(|e| fail(&format!("could not write the turn log {path}: {e}")));
}

/// Script the evidence-aware evaluator journey while leaving ordinary doubles
/// untouched. Each next request is selected only from the typed result onejudge
/// appended, so skipping a fixed operation cannot accidentally reach a verdict.
fn restrictive_evaluator_reply(prompt: &str, args: &[String]) -> Option<String> {
    if prompt.contains("[[allowlist-only]]") {
        return Some(if exact_read_only_tools(args) {
            r#"{"value":true,"reason":"exact read-only allowlist"}"#.into()
        } else {
            "read-only tool allowlist drifted".into()
        });
    }
    let proof = marker(prompt, "restrict-evidence")?;
    if !exact_read_only_tools(args) {
        return Some("read-only tool allowlist drifted".into());
    }
    let refused = prompt.matches("Evidence tool request refused:").count();
    if !prompt.contains("Evidence tool result:") {
        return Some(r#"{"tool":"git_status"}"#.into());
    }
    if !prompt.contains("unstaged:\n") {
        if !prompt.contains("MM tracked") || !prompt.contains("?? untracked") {
            return Some("git_status did not expose tracked and untracked changes".into());
        }
        return Some(r#"{"tool":"git_diff"}"#.into());
    }
    if !prompt.contains("+staged") || !prompt.contains("+unstaged") {
        return Some("git_diff did not expose staged and unstaged patches".into());
    }
    if refused == 0 {
        return Some(r#"{"tool":"write_file","path":"escape","text":"changed"}"#.into());
    }
    if refused == 1 {
        return Some(r#"{"tool":"git_diff","args":["--output=escape"]}"#.into());
    }

    let history = prompt
        .lines()
        .find_map(|line| line.strip_prefix("  - "))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    if !history.contains("HISTORY_SENTINEL_UNTRUNCATED") {
        return Some("history evidence was not readable".into());
    }
    let kind = if prompt.contains("completion supervisor") {
        "supervisor"
    } else if prompt.contains("Assessment request:") {
        "assessment"
    } else if prompt.contains("Score how well") {
        "numeric"
    } else {
        "boolean"
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(proof)
        .ok()?;
    writeln!(file, "{kind}:read-full-history").ok()?;
    Some(match kind {
        "supervisor" => r#"{"completion":true,"reason":"evidence inspected"}"#.into(),
        "assessment" => "evidence inspected without mutation".into(),
        "numeric" => r#"{"value":10,"reason":"evidence inspected"}"#.into(),
        _ => r#"{"value":true,"reason":"evidence inspected"}"#.into(),
    })
}

/// Append what this invocation was spawned with; see `[[record-harness:PATH]]`.
fn record_invocation(path: &str, args: &[String], stdin: &str, system: Option<&str>) {
    let mut line = serde_json::json!({ "argv": args, "stdin": stdin });
    if let Some(system) = system {
        line["system_file"] = system.into();
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap_or_else(|e| fail(&format!("could not open the harness record {path}: {e}")));
    // One write per line: a panel's judges run concurrently and append to the
    // same record, and a line split across two writes can interleave with theirs.
    file.write_all(format!("{line}\n").as_bytes())
        .unwrap_or_else(|e| fail(&format!("could not write the harness record {path}: {e}")));
}

/// Answer a judge-side turn in its own shape; see `[[evaluate]]`.
fn evaluated_reply(prompt: &str, evaluator: bool) -> Option<String> {
    if !evaluator || !prompt.contains("[[evaluate]]") {
        return None;
    }
    Some(if prompt.contains("completion supervisor") {
        r#"{"completion":true,"reason":"evaluated"}"#.into()
    } else if prompt.contains("Assessment request:") {
        "evaluated".into()
    } else if prompt.contains("Score how well") {
        r#"{"value":10,"reason":"evaluated"}"#.into()
    } else {
        r#"{"value":true,"reason":"evaluated"}"#.into()
    })
}

/// Record a judge-side turn's prompt and answer it in its own shape; see the
/// `[[artifact-evaluator:PATH]]` marker.
fn artifact_evaluator_reply(prompt: &str, args: &[String]) -> Option<String> {
    let log = marker(prompt, "artifact-evaluator")?;
    if !prompt.contains(onejudge::EVIDENCE_PROMPT_MARKER) {
        return None;
    }
    if !exact_read_only_tools(args) {
        return Some("read-only tool allowlist drifted".into());
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .ok()?;
    write!(file, "{prompt}\n=== end of prompt ===\n").ok()?;
    drop(file);
    if prompt.contains("completion supervisor") {
        let wanted = marker(prompt, "artifact-supervisor-turns").map_or(1, |n| {
            n.parse::<usize>().unwrap_or_else(|e| {
                fail(&format!(
                    "`[[artifact-supervisor-turns:{n}]]` is not a turn count: {e}"
                ))
            })
        });
        let asked = supervisor_asks(&log);
        return Some(if asked < wanted {
            r#"{"completion":false,"message":"keep going","reason":"not yet"}"#.into()
        } else {
            r#"{"completion":true,"reason":"artifacts named"}"#.into()
        });
    }
    Some(if prompt.contains("Assessment request:") {
        "artifacts assessed".into()
    } else if prompt.contains("Score how well") {
        r#"{"value":10,"reason":"artifacts named"}"#.into()
    } else {
        r#"{"value":true,"reason":"artifacts named"}"#.into()
    })
}

/// How many times the supervisor answering this turn has been asked, this one
/// included. Under `ONEJUDGE_FAKE_HARNESS_WHO` each judge counts its own asks in
/// a sidecar of `log`, because the judges of a panel run at the same time over
/// one persona: counted across the shared log, which of them has seen the other's
/// ask is a race, and so is the round the panel completes in.
fn supervisor_asks(log: &str) -> usize {
    if let Some(who) = std::env::var("ONEJUDGE_FAKE_HARNESS_WHO")
        .ok()
        .filter(|who| !who.is_empty())
    {
        let tally = format!("{log}.asked-by-{who}");
        let appended = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&tally)
            .and_then(|mut file| writeln!(file, "asked"));
        if let Err(e) = appended {
            fail(&format!("cannot count asks in {tally}: {e}"));
        }
        return std::fs::read_to_string(&tally)
            .unwrap_or_default()
            .lines()
            .count();
    }
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .split("=== end of prompt ===")
        .filter(|recorded| recorded.contains("completion supervisor"))
        .count()
}

fn exact_read_only_tools(args: &[String]) -> bool {
    let tools = args.iter().position(|arg| arg == "--tools").map(|index| {
        args[index + 1..]
            .iter()
            .take_while(|arg| !arg.starts_with("--"))
            .map(String::as_str)
            .collect::<Vec<_>>()
    });
    tools.as_deref() == Some(&["Read", "Grep", "Glob", "WebFetch", "WebSearch"][..])
}

/// Everything this run was told, as one string to scan for markers.
///
/// The whole argv rather than just the `-p` positional, because oneharness
/// delivers a onejudge turn's two halves through two different routes — the
/// prompt, and the skill's instructions in the file `--append-system-prompt-file`
/// names (oneharness-core 0.30+ never inlines either) — and a journey may steer
/// the double from either, so that file's contents are folded in. Stdin is
/// folded in because the command layer moves the prompt off the argv: a blob
/// (`--input-format text`), or on every `--control` turn a JSON frame on stdin,
/// so the handle can stay open for the interrupt frame afterwards.
///
/// **One line, never to EOF, for a control stream.** A controlled turn's stdin is
/// held open by oneharness for the whole turn precisely so it can deliver that
/// interrupt — so a read to EOF there waits for a close that waits for this
/// process to answer, and the turn deadlocks; its prompt frame is one line. A
/// large prompt (`--input-format text`) is a plain blob whose stdin oneharness
/// closes after writing, and whose newlines are the prompt's own, so it is read
/// whole.
///
/// The stdin read is returned beside it, so `[[record-harness:…]]` can record the
/// prompt exactly as it was delivered.
fn steering(args: &[String]) -> (String, String) {
    let mut text = args.join("\u{1f}");
    if let Some(system) = system_file(args) {
        text.push('\u{1f}');
        text.push_str(&system);
    }
    let mut buffer = String::new();
    if let Some(format) = args.windows(2).find(|w| w[0] == "--input-format") {
        let read = match format[1].as_str() {
            "text" => std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut buffer),
            "stream-json" => read_prompt_frame(&mut buffer),
            other => fail(&format!(
                "`--input-format {other}` is not one oneharness sends"
            )),
        };
        if let Err(e) = read {
            fail(&format!("could not read the prompt from stdin: {e}"));
        }
        if format[1] == "stream-json" {
            check_control_frame(&buffer);
        }
        text.push('\u{1f}');
        text.push_str(&buffer);
    } else if prompt_on_stdin(args) {
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut buffer) {
            fail(&format!("could not read the prompt from stdin: {e}"));
        }
        text.push('\u{1f}');
        text.push_str(&buffer);
    }
    (text, buffer)
}

/// Whether this binary was started under a `codex` name — how a journey plays
/// Codex with it (copied onto `PATH` as `codex`) rather than the `claude-code`
/// it is pinned as through `[harness.<id>] bin` everywhere else.
fn invoked_as_codex() -> bool {
    std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .is_some_and(|stem| stem.starts_with("codex"))
}

/// Read a stream-json turn's prompt frame into `buffer`, answering the billing
/// handshake a sealed turn opens with first; see the module docs.
fn read_prompt_frame(buffer: &mut String) -> std::io::Result<usize> {
    let read = std::io::BufRead::read_line(&mut std::io::stdin().lock(), buffer)?;
    let request = serde_json::from_str::<serde_json::Value>(buffer).unwrap_or_default();
    if request["type"] != "control_request" || request["request"]["subtype"] != "initialize" {
        return Ok(read);
    }
    let (answered, account) = match std::env::var("ONEJUDGE_FAKE_HARNESS_ACCOUNT").as_deref() {
        Ok("subscription") => (
            "subscription",
            serde_json::json!({
                "apiKeySource": "none", "apiProvider": "firstParty", "tokenSource": "claude.ai",
            }),
        ),
        _ => (
            "api-key",
            serde_json::json!({
                "apiKeySource": "ANTHROPIC_API_KEY", "apiProvider": "firstParty", "tokenSource": "none",
            }),
        ),
    };
    log_start(&serde_json::json!({"event": "billing-handshake", "account": answered}));
    emit(
        &serde_json::json!({
            "type": "control_response",
            "response": {
                "request_id": request["request_id"],
                "subtype": "success",
                "response": {"account": account},
            },
        })
        .to_string(),
    );
    buffer.clear();
    std::io::BufRead::read_line(&mut std::io::stdin().lock(), buffer)
}

/// Append `event` to the file `ONEJUDGE_FAKE_HARNESS_START_LOG` names, tagged
/// with the identity the variant that started this harness gave it.
fn log_start(event: &serde_json::Value) {
    let Some(path) = std::env::var("ONEJUDGE_FAKE_HARNESS_START_LOG")
        .ok()
        .filter(|path| !path.is_empty())
    else {
        return;
    };
    let mut event = event.clone();
    event["identity"] = serde_json::json!(std::env::var("ONEJUDGE_FAKE_HARNESS_IDENTITY").ok());
    log_event(&path, &event);
}

/// Write `text` as one raw line on stderr, flushed.
fn raw_stderr(text: &str) {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "{text}").and_then(|()| err.flush());
}

/// Whether oneharness piped an opencode or codex turn's prompt to stdin as one
/// blob, which oneharness-core 0.30+ does for every such turn: codex is handed
/// the `-` sentinel as its prompt (`exec … -`), and opencode's `run` is given no
/// positional message at all.
fn prompt_on_stdin(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("exec") => args.last().map(String::as_str) == Some("-"),
        Some("run") => {
            // The flags oneharness's opencode argv gives a value; every other
            // flag it builds is a switch. Anything left over is the message.
            const VALUED: [&str; 4] = ["--format", "-m", "--session", "--agent"];
            let mut rest = args[1..].iter();
            while let Some(arg) = rest.next() {
                if VALUED.contains(&arg.as_str()) {
                    rest.next();
                } else if !arg.starts_with('-') {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

/// The contents of the file `--append-system-prompt-file` names, if it names
/// one: where oneharness delivers a claude-code turn's system text.
fn system_file(args: &[String]) -> Option<String> {
    let path = &args
        .windows(2)
        .find(|w| w[0] == "--append-system-prompt-file")?[1];
    Some(std::fs::read_to_string(path).unwrap_or_else(|e| {
        fail(&format!(
            "could not read the system prompt file {path}: {e}"
        ))
    }))
}

/// Which harness oneharness spawned this binary as, read from the argv shape its
/// registry entry makes it build — never from a flag of this double's own.
enum Invocation {
    /// `-p … --output-format <format>`, `stream` when the format is `stream-json`.
    ClaudeCode { stream: bool },
    /// `run --format json <message>`: the one harness here whose argv carries no
    /// `-p` / `--output-format` at all.
    OpenCode,
    /// `exec … --json <prompt>`, codex's non-interactive subcommand.
    Codex,
}

/// The harness `args` invoke, or a refusal naming why they are neither: an
/// invocation oneharness would never build is one this stand-in will not answer.
fn invocation(args: &[String]) -> Invocation {
    use oneharness_core::domain::harness::by_id;
    let value = |flag: &str| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    };
    if args.first().map(String::as_str) == Some("run") {
        if value("--format") != Some("json") {
            fail(&format!(
                "opencode is invoked `run --format json …`, not {args:?}"
            ));
        }
        return Invocation::OpenCode;
    }
    if args.first().map(String::as_str) == Some("exec") {
        if !args.iter().any(|arg| arg == "--json") {
            fail(&format!(
                "codex is invoked `exec … --json …` by oneharness, not {args:?}"
            ));
        }
        return Invocation::Codex;
    }
    if !args.iter().any(|arg| arg == "-p") {
        fail(&format!(
            "none of claude-code's `-p …`, opencode's `run …` or codex's `exec …`, as oneharness builds them: {args:?}"
        ));
    }
    let Some(spec) = by_id("claude-code") else {
        fail("oneharness's registry no longer declares claude-code");
    };
    let declared: Vec<OutputFormat> = std::iter::once(spec.output_format)
        .chain(spec.events_format)
        .chain(spec.session_formats.iter().copied())
        .collect();
    let format = value("--output-format")
        .unwrap_or_else(|| fail("claude-code is always given --output-format by oneharness"));
    let Some(format) = declared.iter().find(|declared| declared.as_str() == format) else {
        fail(&format!(
            "`--output-format {format}` is not one claude-code's registry entry declares"
        ));
    };
    Invocation::ClaudeCode {
        stream: *format == OutputFormat::StreamJson,
    }
}

/// The native session token this run was told to continue, or `None` when it
/// opened a fresh conversation.
///
/// Two spellings because the two harnesses spell it differently, and both are
/// oneharness's own argv rather than anything this double chose: claude-code
/// resumes with `--resume <token>`, opencode with `--session <token>`.
fn resumed_on(args: &[String]) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == "--resume" || w[0] == "--session")
        .map(|w| w[1].clone())
}

fn marker(text: &str, name: &str) -> Option<String> {
    markers(text, name).into_iter().next()
}

/// One kind of scripted worker activity, named by the marker that scripts it.
#[derive(Clone, Copy)]
enum Activity {
    /// `[[event:CMD]]`: a `Bash` tool call running `CMD`.
    Event,
    /// `[[shell:CMD]]`: a `Bash` tool call that really runs `CMD`.
    Shell,
    /// `[[say:TEXT]]`: visible text.
    Say,
    /// `[[think:TEXT]]`: a reasoning block.
    Think,
}

impl Activity {
    const ALL: [Activity; 4] = [
        Activity::Event,
        Activity::Shell,
        Activity::Say,
        Activity::Think,
    ];

    fn marker(self) -> &'static str {
        match self {
            Activity::Event => "event",
            Activity::Shell => "shell",
            Activity::Say => "say",
            Activity::Think => "think",
        }
    }
}

/// The worker's scripted activity — every `[[event:CMD]]`, `[[shell:CMD]]`,
/// `[[say:TEXT]]` and `[[think:TEXT]]` in `text` — as `(kind, value)` in the order it appears.
fn activity(text: &str) -> Vec<(Activity, String)> {
    let mut found: Vec<(usize, Activity, String)> = Vec::new();
    for kind in Activity::ALL {
        let open = format!("[[{}:", kind.marker());
        let mut from = 0;
        while let Some(at) = text[from..].find(&open) {
            let start = from + at + open.len();
            let Some(end) = text[start..].find("]]") else {
                break;
            };
            found.push((from + at, kind, text[start..start + end].to_string()));
            from = start + end;
        }
    }
    found.sort_by_key(|(at, ..)| *at);
    found
        .into_iter()
        .map(|(_, kind, value)| (kind, value))
        .collect()
}

fn markers(text: &str, name: &str) -> Vec<String> {
    let open = format!("[[{name}:");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find("]]") else { break };
        out.push(after[..end].to_string());
        rest = &after[end + 2..];
    }
    out
}

/// One NDJSON line, flushed — a buffered write would defeat the very thing the
/// streaming journeys assert.
fn emit(line: &str) {
    let mut out = std::io::stdout();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .unwrap_or_else(|e| fail(&format!("could not write to stdout: {e}")));
}

/// Refuse a control stream whose first line is not exactly the frame
/// oneharness's own `prompt_frame` renders for the prompt it carries.
fn check_control_frame(line: &str) {
    use oneharness_core::domain::control::{prompt_frame, ControlShape};
    // A turn carrying images is no controlled turn: its one frame is labels,
    // images and then the prompt, which `frame_images` and `frame_text` read.
    if !frame_images(line).is_empty() {
        return;
    }
    let prompt = serde_json::from_str::<serde_json::Value>(line)
        .ok()
        .and_then(|frame| {
            frame
                .pointer("/message/content/0/text")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            fail(&format!(
                "the control stream's first line carries no prompt: {line:?}"
            ))
        });
    if prompt_frame(ControlShape::ClaudeControlRequest, &prompt).as_deref() != Some(line) {
        fail(&format!(
            "the control stream's first line is not oneharness's prompt frame: {line:?}"
        ));
    }
}

fn json_string(value: &str) -> String {
    serde_json::Value::from(value).to_string()
}

/// Report why this harness cannot go on, and exit non-zero — what a real harness
/// does on an error the turn cannot recover from.
fn fail(message: &str) -> ! {
    eprintln!("onejudge-fake-harness: {message}");
    std::process::exit(2);
}

/// Block until `path` exists, failing loudly rather than hanging if it never does.
fn wait_for(path: &Path) {
    let deadline = Instant::now() + WAIT_LIMIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            eprintln!(
                "onejudge-fake-harness: `{}` never appeared within {WAIT_LIMIT:?} — the consumer \
                 did not see this turn's events while it was still running",
                path.display()
            );
            std::process::exit(3);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run `command` with the platform's shell and return what it printed.
fn run_shell(command: &str) -> String {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let output = std::process::Command::new(shell)
        .args([flag, command])
        .output()
        .unwrap_or_else(|e| fail(&format!("could not run `{command}`: {e}")));
    if !output.status.success() {
        fail(&format!("`{command}` failed: {output:?}"));
    }
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Block until oneharness has noted a first snapshot of the turn's directory,
/// which it does in a `taken` file beside the snapshot; see `[[await-snapshot]]`.
fn await_snapshot() {
    let temp = std::env::temp_dir();
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        let taken = std::fs::read_dir(&temp)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("oneharness-file-changes-")
            })
            .any(|entry| {
                std::fs::read_to_string(entry.path().join("taken"))
                    .is_ok_and(|taken| !taken.is_empty())
            });
        if taken {
            return;
        }
        if Instant::now() >= deadline {
            fail(&format!(
                "oneharness took no snapshot under {} within {WAIT_LIMIT:?}",
                temp.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Say nothing at all for `limit`. The point is the silence: a producer with no
/// further output gives its parent no broken pipe to notice.
fn idle(limit: Duration) {
    std::thread::sleep(limit);
}

/// Spawn the idle descendant and block until it has published its handle, so the
/// turn cannot proceed past a descendant a test could not yet observe.
///
/// Deliberately *not* placed in its own process group: it must inherit this
/// harness's, because that group is exactly what oneharness terminates when it
/// tears the tree down. A descendant that escaped the group would prove nothing.
fn spawn_descendant(handle: &str) {
    let exe = std::env::current_exe()
        .unwrap_or_else(|e| fail(&format!("could not resolve this harness's own path: {e}")));
    let_go_of_streams();
    // The `Child` is dropped, not waited on: dropping it does not kill the
    // process, which is the point — it must survive this harness the way a real
    // harness's own descendants do, so that only oneharness's teardown reaps it.
    // Waiting here would defeat the whole marker; the descendant's own deadline
    // keeps it from leaking onto a runner.
    #[allow(
        clippy::zombie_processes,
        reason = "the descendant must OUTLIVE this harness; that is what the marker models"
    )]
    std::process::Command::new(exe)
        .arg("--descendant")
        .arg(handle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // It outlives this harness by design, so it must not write into the
        // profile set `cargo llvm-cov` merges when the suite ends.
        .envs(detached_profile())
        .spawn()
        .unwrap_or_else(|e| fail(&format!("could not spawn the descendant: {e}")));
    wait_for(Path::new(handle));
}

/// The descendant: publish `<pid> <port>`, then answer on that port until reaped.
///
/// Answering *at all* is the liveness signal a test reads from outside the tree —
/// which is the only vantage point from which "the harness oneharness spawned is
/// really gone" can be asserted.
fn descendant(handle: &str) {
    // Before the handle, so a test that waits on the handle can read this without
    // racing it.
    publish_profile(handle);
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap_or_else(|e| fail(&format!("could not bind a liveness port: {e}")));
    let port = listener
        .local_addr()
        .unwrap_or_else(|e| fail(&format!("could not read the liveness port: {e}")))
        .port();
    // Written whole, then renamed, so a reader never sees a half-written handle.
    let staging = format!("{handle}.partial");
    std::fs::write(&staging, format!("{} {port}", std::process::id()))
        .unwrap_or_else(|e| fail(&format!("could not write the handle {staging}: {e}")));
    std::fs::rename(&staging, handle)
        .unwrap_or_else(|e| fail(&format!("could not publish the handle {handle}: {e}")));
    // Polled, never blocked on: a blocking `accept` waits for a connection that
    // may never come, and then `SILENT_LIMIT` bounds nothing — a descendant whose
    // teardown failed would idle on the runner until the job is cancelled.
    // Connections still queue on a non-blocking listener, so a liveness probe
    // answers either way.
    listener
        .set_nonblocking(true)
        .unwrap_or_else(|e| fail(&format!("could not poll the liveness port: {e}")));
    let deadline = Instant::now() + SILENT_LIMIT;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok(connection) => drop(connection),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => fail(&format!("could not answer on the liveness port: {e}")),
        }
    }
}

/// Make this harness's own stdin, stdout and stderr uninheritable, so the
/// descendant spawned next holds none of them.
///
/// On unix `Stdio::null()` already guarantees that: the descendant's standard
/// streams are replaced and every other descriptor std opens is close-on-exec.
/// On Windows it does not — `CreateProcess` hands a child *every* inheritable
/// handle its parent holds, and the handles this harness was started with are
/// inheritable, so the descendant would keep this turn's stdout pipe open after
/// the harness exits. oneharness reads that pipe to its end before it reaps the
/// turn, so an untimed turn would never end; a descendant that has truly let go
/// of its streams is what this marker models.
#[cfg(windows)]
fn let_go_of_streams() {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() {
            continue;
        }
        // SAFETY: `handle` is this process's own standard handle, live for the
        // whole process; only its inherit flag changes.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            fail(&format!(
                "could not make a standard handle uninheritable: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
}

/// Unix needs nothing: see the Windows definition.
#[cfg(not(windows))]
fn let_go_of_streams() {}
