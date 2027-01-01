//! `onejudge-fake-oneharness` — a deterministic stand-in for the real `oneharness`
//! CLI, so the `OneharnessProvider` path is exercised end-to-end (real argv,
//! real subprocess, real report parsing) without a live harness or model.
//!
//! Its report is built from **oneharness's own types**
//! (`oneharness_core::domain::report`) and then serialized, never hand-written
//! JSON. That is what keeps the double honest: the document the e2e suite feeds
//! the real reader is the document oneharness's own contract produces, so a field
//! that changes upstream changes here by construction instead of leaving the suite
//! passing against a shape nothing emits any more.
//!
//! It reads the prompt from stdin (`--prompt-file -`), classifies it by shape
//! (skill respond / simulated user / judge), and emits a `oneharness run` JSON
//! report on stdout. It mirrors the real `run` flag contract (unrecognized flags
//! exit non-zero) and the `oneharness init [PATH] [--force]` subcommand, so both a
//! live-path arg bug and `onejudge init` are caught/covered here. Markers in
//! `--system` steer the skill turn: `[[reply:TEXT]]` sets the reply,
//! `[[event:CMD]]` adds a `bash` tool event, `[[say:TEXT]]` and `[[think:TEXT]]`
//! add the worker's own `message` and `reasoning` events (all three repeatable,
//! reported in the order they appear), `[[fail:KIND]]` returns a classified
//! `failure_kind`, `[[status:TOKEN]]` returns a terminal status that carries no
//! `failure_kind` at all (`timeout`, `spawn-error`, `skipped`),
//! `[[later:PATH]]` splits `--system` in two — the first worker turn reads
//! the markers before it and leaves PATH behind, every later turn reads only the
//! markers after it, so one conversation's turns can differ — and
//! `[[reject-session]]` (in `--system` on
//! the worker side, in the prompt on the judge side) makes a `--session` run exit non-zero with oneharness's
//! `does not support --session` text (the graceful-retry path).
//! `[[echo-mock-harness]]` replies with the `--mock-harness` ids the run was
//! spawned with (`none` for an unmocked one), so the deterministic-harness
//! passthrough is asserted against the real argv.
//!
//! **A completed turn that said nothing.** `[[no-text]]` reports a successful
//! result whose `text` is null while the harness's raw process output sits on
//! `stdout` — the shape a codex app-server turn produced on every one of 26
//! consecutive turns. onejudge must report that turn as an *empty* reply and never
//! publish the raw output as the model's words. Unlike most markers it is read
//! from `--system` on the worker side and from the prompt on the judge side, so one
//! run can drive either party.
//!
//! **Fallback chains.** `[[fallback:ID|REASON,…]]` reports the run the way
//! `run_mode = "fallback"` does: one result per *attempted* candidate — the listed
//! ones fallen through, in order — then the candidate that ran, with the matching
//! `fallback` block. `[[fallback-exhausted:ID|REASON,…]]` reports the chain where
//! nothing could run (`fallback.ran` null), which is the shape onejudge must turn
//! into one classified error rather than a turn.
//!
//! **Telemetry and history.** The measured trace always rides on the result that
//! ran, as `RunResult::telemetry` (oneharness report schema `0.5`). `[[history:PATH]]`
//! additionally writes the per-candidate history record oneharness writes for every
//! attempt — its real event-sourced JSONL (`HistoryLine::Run`) — to PATH and reports
//! it as `history_file`, so the suite drives onejudge's read of it through
//! oneharness's own reader. That record is the only source of a `history_id`, and
//! its *measurements* are deliberately different sentinels: onejudge must read the
//! result, so a build that re-read the file reports those instead and fails
//! loudly. They still have to be a coherent record — oneharness validates its own
//! run lines on read (`model_ms + tool_ms <= duration_ms`) and drops one that is
//! not, which would take the `history_id` with it.
//! `[[recorded:PATH]]` instead reports PATH as `history_file` and writes nothing:
//! the session file is one an earlier oneharness already left in its store, so a
//! test can hold onejudge's read to a store laid out as released cores wrote it.
//! Without either marker there is no record to name, so the id alone is inlined
//! on the result (the "producer that supplies its own id" case onejudge also
//! accepts), which keeps the rest of the suite independent of a shared on-disk store.
//!
//! Under `--stream` it speaks the **streamed provider protocol**
//! (`docs/streaming.md`) instead: one `{"type":"event","event":{…}}` line per tool
//! event, flushed as it is written, then the terminal
//! `{"type":"result","report":{…}}` line. Further markers steer that stream:
//! `[[stream-wait:PATH]]` blocks before the terminal line until `PATH` exists (so
//! a test can prove its events really arrived *during* the turn, and a build that
//! buffered them deadlocks into a loud timeout instead of passing),
//! `[[stream-reindex]]` announces a Codex thread-index rebuild before the events,
//! `[[stream-bare]]` writes the bare report a degraded run writes,
//! `[[stream-garbage]]` a non-JSON line, `[[stream-unknown]]` an envelope type the
//! protocol does not model, `[[stream-truncate]]` ends after the events with no
//! terminal line, `[[stream-trailing:unknown|event|result]]` writes one more line
//! *after* the terminal one, and `[[stream-then-fail]]` writes a complete stream
//! and then exits non-zero.
//!
//! `[[stream-descendant:HANDLE]]` models oneharness's **cancellation** contract
//! instead: it spawns a harness stand-in in its own process group (unreachable by
//! anything onejudge signals), publishes that process's pid and a liveness port to
//! HANDLE, and streams until its stdout breaks — the signal oneharness turns into
//! `StreamStep::Stop` and a `Finish::Terminate` of the tree it owns. A consumer
//! that kills this process instead never gets there, and the stand-in survives.
//!
//! **Process grouping.** `[[orphan:HANDLE]]` spawns a harness stand-in that stays
//! in *this* process's OS process group and is never torn down — the leaked harness
//! an embedder's group has to reach — publishes its pid and liveness port to
//! HANDLE, and then reports normally. `[[hold:PATH]]` blocks until PATH exists (it
//! never does, in the grouping journey), so the run is still in flight when the
//! embedder cancels. Unlike every other marker these two are read from `--system`
//! on the **worker** side and from the **prompt** on the judge side — the supervisor
//! prompt inlines the task, so one run can steer both parties. See
//! `docs/spawn-hook.md`.
//!
//! **Turn control.** `--control` opens a real unix socket at the path
//! `oneharness_core`'s own `socket_path` names, writes the session record
//! `oneharness interrupt` reads before it dials, and reports the `control` block
//! — so the address onejudge
//! publishes is one an interrupt can actually resolve. `[[control-store:DIR]]` is
//! required for a controlled run (the double refuses to touch the platform session
//! store, which is the developer's own), `[[control-linger:SINK]]` hands the socket
//! to a child that outlives the report — the only way an out-of-process interrupt
//! can reach the turn the report just named — and records every frame delivered
//! into the live turn's stdin at SINK, and `[[control-unsupported:ID]]` refuses the
//! ask the way a harness with no control mechanism does. See `docs/control.md`.
//!
//! **A redirected turn.** `[[redirected]]` — in a persona, which the supervisor
//! prompt inlines — reports the run's control block carrying one *served
//! redirection* (oneharness's own `ControlEvent`), and makes the supervisor answer
//! the correction in prose instead of the question. onejudge must notice the
//! redirection from the report and re-ask naming it; a build that does not never
//! gets a parseable answer. `[[redirected-always]]` reports the same redirection
//! and never recovers, so the bounded re-ask is spent and the run settles.
//!
//! **What a party was actually given.** `[[record-prompt:PATH]]` — read from
//! `--system` on the worker side and from the prompt on the judge side — appends the
//! whole prompt to `PATH`, so a test can assert on the framing onejudge composed
//! rather than on a re-derivation of it. `[[record-argv:PATH]]`, read the same
//! way, appends the argv the run was spawned with, so a test can assert on what
//! onejudge asked oneharness for (`--format json`, which this double accepts and
//! whose only other value, `text`, it refuses as unreadable).
//!
//! **A supervisor with nothing to say.** In a *persona* (which the supervisor
//! prompt inlines), `[[supervisor-silent]]` answers `completion:false` with no
//! `message` every time it is asked, and `[[supervisor-silent-once]]` answers that
//! way until the re-ask arrives carrying its correction and then names a real next
//! instruction — the two halves of the bounded re-ask, driven through the real
//! judge-side seam.
//!
//! **A supervisor with nothing parseable to say.** `[[supervisor-prose]]` answers
//! every ask with the paragraph a real supervisor wrote in place of an object —
//! the answer that once failed a member carrying finished work as a `protocol`
//! failure — and `[[supervisor-prose-once]]` answers that way until the re-ask
//! arrives carrying the correction naming the shape, then decides. Both from a
//! turn oneharness reports as `ok`: the harness delivered, the model wrote prose.
//! `[[supervisor-exit]]` is the contrast — the supervisor *process* fails, which
//! is a transport failure and must stay fatal on its first occurrence.
//!
//! `[[stream-silent-descendant:HANDLE]]` (Unix) models the same contract for a
//! harness that produces **no output**, which is the case a broken pipe cannot
//! reach: it writes one event and then goes silent forever, tearing the stand-in
//! down only on SIGTERM — exactly as real oneharness does, by polling for
//! cancellation on its own slice rather than only when the harness writes.
//!
//! **The real engine, one process down.** With `ONEJUDGE_FAKE_ONEHARNESS_ENGINE=1`
//! in its environment this double stops scripting anything: `run` parses the argv
//! onejudge spawned it with into the `RunRequest` it names and hands it to the
//! linked `oneharness_core` engine — the code `oneharness run` itself runs — and
//! `config` prints the attributed `ConfigReport` that `oneharness config` prints
//! for the same `--config` list. The harness it then spawns is whatever the config
//! names (`onejudge-fake-harness` in the suite), so the *spawning* seam can be held
//! to the harness argv and prompt a real oneharness produces, exactly as the
//! in-process seam is. See [`engine`].
//!
//! Lives in the `publish = false` `onejudge-test-doubles` crate; never shipped to a
//! consumer.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::time::{Duration, Instant};

/// Shared with the other doubles, because the detached children that must stay
/// out of the coverage merge are spawned from more than one binary.
#[path = "support/coverage.rs"]
mod coverage;

use coverage::{detached_profile, publish_profile};

use oneharness_core::domain::events::ActionEvent;
use oneharness_core::domain::fallback::FallThroughReason;
use oneharness_core::domain::history::{
    HistoryId, HistoryLabels, HistoryLine, HistoryRecord, HistoryRunRecord,
};
use oneharness_core::domain::mode::PermissionMode;
use oneharness_core::domain::report::{
    ExecutionTelemetry, FallThrough, FallbackReport, OutputFormat, RunReport, RunResult,
    SessionReport, Status,
};
use oneharness_core::domain::session::SessionPhase;
use oneharness_core::domain::signals::{FailureKind, Usage};
use serde_json::{json, Value};

/// The harness this double claims to be, so a result carries a real identity.
const HARNESS: &str = "claude-code";

/// The raw process output a `[[no-text]]` result carries: the harness protocol's
/// own framing, carrying no model-authored character. Distinctive enough that a
/// test can assert it reached nothing onejudge hands back.
const RAW_PROCESS_OUTPUT: &str =
    r#"{"jsonrpc":"2.0","method":"agentMessage","params":{"text":""}}"#;

fn main() {
    // `oneharness init [PATH] [--force]` scaffolds a config file, mirroring the
    // real subcommand so `onejudge init` can be driven end-to-end without a live
    // oneharness. It is a positional-first verb, so handle it before flag parsing.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("init") {
        run_init(&argv[1..]);
    }
    // Not an oneharness verb: this is how the double re-execs itself as the
    // *harness* stand-in for `[[stream-descendant:…]]`. Handled before flag
    // parsing for the same reason `init` is.
    if argv.first().map(String::as_str) == Some("--descendant") {
        let Some(handle) = argv.get(1) else {
            emit_error("--descendant needs a handle path");
        };
        run_descendant(handle);
    }
    // The two halves of a lingering control socket, re-exec'd for the same reason:
    // a socket only oneharness's own process owns cannot outlive it, and the e2e
    // has to address the turn from outside after the report names it.
    #[cfg(unix)]
    if argv.first().map(String::as_str) == Some("--control-server") {
        let (Some(socket), Some(sink)) = (argv.get(1), argv.get(2)) else {
            emit_error("--control-server needs a socket path and a sink path");
        };
        control::run_server(socket, sink);
    }
    #[cfg(unix)]
    if argv.first().map(String::as_str) == Some("--control-harness") {
        let Some(sink) = argv.get(1) else {
            emit_error("--control-harness needs a sink path");
        };
        control::run_harness(sink);
    }

    // The release this double says it is, for a journey about one onejudge refuses.
    if argv == ["--version"] {
        let version = std::env::var("ONEJUDGE_FAKE_ONEHARNESS_VERSION")
            .unwrap_or_else(|_| emit_error("--version needs ONEJUDGE_FAKE_ONEHARNESS_VERSION"));
        println!("oneharness {version}");
        return;
    }

    if std::env::var_os(engine::ENGINE_ENV).is_some() {
        engine::run(&argv);
    }

    let flags = parse_flags();
    let mut prompt = String::new();
    if std::io::stdin().read_to_string(&mut prompt).is_err() {
        emit_error("could not read prompt from stdin");
    }

    // `json` is the only view this double prints; the real `run` would print a
    // human-readable text view under `--format text`, which no reader parses.
    if let Some(format) = flags.value("--format").filter(|f| *f != "json") {
        emit_error(&format!(
            "`--format {format}` is not machine-readable (the fake prints only json)"
        ));
    }
    let is_agent = !(prompt.contains("completion supervisor")
        || prompt.contains("role-playing the USER")
        || prompt.contains("Assessment request:")
        || prompt.contains("Criterion:") && prompt.contains(onejudge::EVIDENCE_PROMPT_MARKER));
    let system = later_turns(flags.value("--system").unwrap_or(""), is_agent);
    let session = flags.value("--session").map(str::to_string);

    // Marker for the e2e non-zero-exit error path: a real oneharness process
    // failure (as opposed to a harness failure, which is reported in the JSON).
    if system.contains("[[proc-exit]]") {
        emit_error("deliberate non-zero exit for the e2e error path");
    }

    // The process-grouping and control journeys (`docs/spawn-hook.md`,
    // `docs/control.md`). Read from `--system` on the worker side and from the
    // prompt on the judge side, because those are the two texts a caller controls
    // per party — which is what lets ONE run drive both halves of a two-party tree,
    // and what makes the judge side's own socket reachable now that it has one.
    let steering = if is_agent { system } else { prompt.as_str() };

    // Session-degradation path: mimic oneharness rejecting `--session` on a harness
    // that exposes no session id headlessly. onejudge must retry without --session.
    // Read from the steering text, so either party's harness can be the one that
    // cannot bind a session.
    if session.is_some() && steering.contains("[[reject-session]]") {
        eprintln!(
            "harness `goose` does not support --session: it exposes no session id \
             headlessly, so a named handle cannot be mapped to it. supported: claude-code"
        );
        std::process::exit(1);
    }

    // `--control` is validated before anything runs, exactly as oneharness
    // validates it: every refusal here is a usage error the caller must be able to
    // degrade from without having paid for a turn.
    let control_wanted = flags.switch("--control");
    if control_wanted {
        control::validate(session.as_deref(), steering);
    }
    // The exact text this party was given, appended verbatim. It is the only way to
    // assert on the *framing* a party was handed — the prompt onejudge composed, not
    // a re-derivation of it — across the real subprocess boundary.
    if let Some(path) = marker(steering, "record-prompt") {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap_or_else(|e| emit_error(&format!("could not open the prompt log: {e}")));
        file.write_all(format!("{prompt}\n=== end of prompt ===\n").as_bytes())
            .unwrap_or_else(|e| emit_error(&format!("could not write the prompt log: {e}")));
    }
    // The argv this invocation was spawned with, one line per argument, appended
    // after a `=== argv ===` header — so a test asserts on what onejudge asked
    // oneharness for, across the real subprocess boundary.
    if let Some(path) = marker(steering, "record-argv") {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap_or_else(|e| emit_error(&format!("could not open the argv log: {e}")));
        let args: Vec<String> = std::env::args().skip(1).collect();
        file.write_all(format!("=== argv ===\n{}\n", args.join("\n")).as_bytes())
            .unwrap_or_else(|e| emit_error(&format!("could not write the argv log: {e}")));
    }
    if let Some(handle) = marker(steering, "orphan") {
        orphan_harness(handle);
    }
    if let Some(path) = marker(steering, "hold") {
        wait_for_path(path, "the [[hold:…]] marker was never released");
    }

    if prompt.contains("completion supervisor") && prompt.contains("[[supervisor-exit]]") {
        emit_error("deliberate non-zero exit on the supervisor side");
    }
    let mut ran = if prompt.contains("completion supervisor") {
        ok_result(supervisor_text(&prompt), &prompt)
    } else if prompt.contains("role-playing the USER") {
        ok_result("Understood — please continue.".into(), &prompt)
    } else if prompt.contains("Criterion:") && prompt.contains(onejudge::EVIDENCE_PROMPT_MARKER) {
        ok_result(judge_text(&prompt), &prompt)
    } else if prompt.contains("Assessment request:") {
        // `[[assess-empty]]` yields a well-formed reply with empty text, driving
        // the provider's empty-assessment guard across the real subprocess.
        let text = if prompt.contains("[[assess-empty]]") {
            String::new()
        } else {
            "No follow-up work remains.".into()
        };
        ok_result(text, &prompt)
    } else {
        respond_result(
            system,
            session.as_deref(),
            // Every `--mock-harness` given, comma-joined, so a marker can echo
            // back each value rather than only the last.
            Some(flags.values("--mock-harness").join(","))
                .filter(|joined| !joined.is_empty())
                .as_deref(),
            &prompt,
        )
    };
    // A turn that completed while reporting no reply text, with the harness
    // process's raw output left on the result — protocol exhaust, not the model's
    // words. Applied to whichever party the steering text names, so the worker side
    // and the judge side are both reachable.
    if steering.contains("[[no-text]]") {
        ran.text = None;
        ran.stdout = RAW_PROCESS_OUTPUT.into();
    }
    if let Some(harness_id) = marker(system, "harness") {
        let replacement = base_result(harness_id);
        ran.harness = replacement.harness;
        ran.variant = replacement.variant;
        ran.harness_id = replacement.harness_id;
        ran.bin = replacement.bin;
    }
    if let Some(native) = session
        .as_deref()
        .or(Some(if is_agent { "agent" } else { "judge" }))
    {
        ran.session_id = Some(format!("native-{native}"));
    }

    // A fallback chain reports one result per ATTEMPTED candidate: the ones it fell
    // through first, then the one that ran (or, when exhausted, only the failures).
    let exhausted = marker(system, "fallback-exhausted");
    let chain = exhausted.or_else(|| marker(system, "fallback"));
    let fell_through: Vec<(String, FallThroughReason)> = chain
        .map(|spec| {
            spec.split(',')
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    let (id, reason) = entry.split_once('|').unwrap_or((entry, "auth"));
                    (id.to_string(), fall_through_reason(reason))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut results: Vec<RunResult> = fell_through
        .iter()
        .map(|(id, reason)| fell_through_result(id, *reason))
        .collect();
    let fallback = chain.map(|_| FallbackReport {
        ran: exhausted.is_none().then(|| ran.harness_id.clone()),
        fell_through: fell_through
            .iter()
            .map(|(id, reason)| FallThrough {
                harness: id.split(':').next().unwrap_or(id).to_string(),
                reason: *reason,
                // The candidate's own account of the refusal, which this double
                // has none of beyond the token it was told to produce.
                detail: None,
            })
            .collect(),
        // Every chain this double builds either ran a candidate or fell every one
        // of them through with a named reason, so no candidate stops it unexplained.
        stopped_without_work: false,
    });
    let ran_index = (exhausted.is_none()).then(|| {
        results.push(ran.clone());
        results.len() - 1
    });

    // The measured trace oneharness puts on the result it ran (report schema
    // `0.5`). A fallen-through candidate gets none — it never reached the boundary
    // a trace is measured between.
    if let Some(index) = ran_index {
        if matches!(results[index].status, Status::Ok) && results[index].failure_kind.is_none() {
            results[index].telemetry = Some(provider_measured(is_agent));
        }
    }

    // The published work reading, derived by oneharness's own rule from each
    // finished result rather than asserted here — the double reports what the
    // real producer would report for the same envelope.
    let results: Vec<RunResult> = results
        .into_iter()
        .map(RunResult::with_work_evidence)
        .collect();

    let failed = ran_index.is_none()
        || results[ran_index.unwrap_or(0)].failure_kind.is_some()
        || !matches!(
            results[ran_index.unwrap_or(0)].status,
            Status::Ok | Status::Nonzero
        );

    // The history record oneharness writes per attempt, when the test asked for it.
    // `[[recorded:PATH]]` names a record already on disk, and writes nothing.
    let history_file = marker(system, "history")
        .map(|path| {
            write_history(path, &results);
            path.to_string()
        })
        .or_else(|| marker(system, "recorded").map(str::to_string));

    // The control block, and with it the session record `oneharness interrupt`
    // reads before it dials. Built here rather than up front because both bind to
    // the candidate that RAN — which a fallback chain does not know until now.
    let control = control_wanted.then(|| {
        control::open(
            session.as_deref().unwrap_or_else(|| {
                emit_error("--control needs --session, as oneharness's validation requires")
            }),
            flags.value("--cwd").unwrap_or("."),
            ran_index.map_or(HARNESS, |index| results[index].harness_id.as_str()),
            steering,
        )
    });

    let report = RunReport {
        schema_version: oneharness_core::domain::report::SCHEMA_VERSION.into(),
        oneharness_version: "0.6.9-fake".into(),
        prompt: prompt.clone(),
        model: None,
        models: None,
        resume: None,
        fork: false,
        session: session.as_deref().map(|name| SessionReport {
            // The SANITIZED handle, exactly as oneharness's `finalize_session`
            // reports it: it is what the store keyed the record on, and therefore
            // what an `oneharness interrupt` has to be told.
            name: oneharness_core::domain::history::sanitize_name(name),
            phase: SessionPhase::Create,
            token: Some(format!("native-{name}")),
            store_file: None,
        }),
        permission_mode: PermissionMode::Default,
        bypass_permissions: false,
        dry_run: false,
        schema: None,
        schema_max_retries: None,
        batch: None,
        fallback,
        mock_rules: None,
        spy_file: None,
        history_file,
        config_files: Vec::new(),
        control,
        results,
    };

    let mut document = serde_json::to_value(&report)
        .unwrap_or_else(|e| emit_error(&format!("could not serialize the report: {e}")));
    // Without an on-disk history store there is no record to name, so the id rides
    // on the result instead — the "producer supplies its own history id" case.
    // `[[history:PATH]]` exercises the real store, which is the only source of a
    // record id. The *measurements* are on the result either way, above.
    if report.history_file.is_none() {
        if let Some(index) = ran_index.filter(|_| !failed) {
            let telemetry = inline_telemetry(is_agent, &prompt);
            if let Some(result) = document["results"].get_mut(index) {
                for (key, value) in telemetry {
                    result[key] = value;
                }
            }
        }
    }

    if flags.switch("--stream") {
        emit_stream(system, &document);
    } else {
        write_line(&document);
    }
    // oneharness reports a harness failure in the JSON *and* exits non-zero.
    if failed {
        std::process::exit(1);
    }
}

/// The measured trace oneharness reports on the result it ran.
fn provider_measured(is_agent: bool) -> ExecutionTelemetry {
    let at = |instant: &str| {
        instant
            .parse()
            .unwrap_or_else(|e| emit_error(&format!("`{instant}` is not a run instant: {e}")))
    };
    ExecutionTelemetry::ProviderMeasured {
        started_at: at(if is_agent {
            "2026-01-01T00:00:00.000Z"
        } else {
            "2026-01-01T00:00:01.000Z"
        }),
        finished_at: Some(at(if is_agent {
            "2026-01-01T00:00:00.013Z"
        } else {
            "2026-01-01T00:00:01.006Z"
        })),
        model_ms: Some(if is_agent { 10 } else { 5 }),
        tool_ms: Some(if is_agent { 3 } else { 1 }),
        time_to_first_token_ms: Some(if is_agent { 2 } else { 1 }),
    }
}

/// The record id a producer that keeps no history store inlines on its result.
fn inline_telemetry(is_agent: bool, prompt: &str) -> Vec<(&'static str, Value)> {
    let role = if is_agent { "agent" } else { "judge" };
    vec![(
        "history_id",
        json!(format!("history-{role}-{}", prompt.len())),
    )]
}

fn ok_result(text: String, prompt: &str) -> RunResult {
    let mut result = base_result(HARNESS);
    result.text = Some(text);
    result.usage = usage(prompt);
    result
}

fn base_result(harness_id: &str) -> RunResult {
    let (harness, variant) = match harness_id.split_once(':') {
        Some((base, variant)) => (base.to_string(), Some(variant.to_string())),
        None => (harness_id.to_string(), None),
    };
    RunResult {
        harness,
        variant,
        harness_id: harness_id.into(),
        bin: harness_id.into(),
        available: true,
        status: Status::Ok,
        prompt: None,
        model: None,
        observed_model: None,
        exit_code: Some(0),
        duration_ms: Some(30),
        telemetry: None,
        command: vec![harness_id.into(), "--print".into()],
        output_format: OutputFormat::Json,
        text: None,
        text_source: Some("json:result".into()),
        usage: Usage::default(),
        usage_source: Some("json".into()),
        calls: None,
        diagnostics: Vec::new(),
        session_id: None,
        events: None,
        events_source: None,
        structured: None,
        schema_valid: None,
        schema_attempts: None,
        schema_error: None,
        failure_kind: None,
        failure_kind_source: None,
        work: None,
        stdout: String::new(),
        stderr: String::new(),
        error: None,
        overlay_env: std::collections::BTreeMap::new(),
        overlay_timings: None,
        codex_reindex: None,
        startup: None,
        skills: Vec::new(),
        skills_invoked: None,
        domain: None,
        text_chars: None,
    }
}

/// One candidate a fallback chain routed around, shaped the way oneharness shapes
/// it: `not-installed` never ran (`skipped`), the rest were refused before doing
/// any work (a classified `failure_kind` on a non-zero run).
fn fell_through_result(harness_id: &str, reason: FallThroughReason) -> RunResult {
    let mut result = base_result(harness_id);
    result.exit_code = Some(1);
    result.duration_ms = None;
    result.error = Some(format!(
        "candidate `{harness_id}` could not run ({})",
        reason.as_str()
    ));
    match reason {
        FallThroughReason::NotInstalled => {
            result.status = Status::Skipped;
            result.available = false;
            result.exit_code = None;
        }
        FallThroughReason::SpawnError => result.status = Status::SpawnError,
        other => {
            result.status = Status::Nonzero;
            result.failure_kind = Some(failure_kind(&other.as_str().replace('-', "_")));
            result.failure_kind_source = Some("stderr".into());
        }
    }
    if reason == FallThroughReason::ModelMismatch {
        // The refusal oneharness makes when the harness names, on its own
        // protocol and before any token is spent, a model other than the one
        // requested: the report carries both halves, the requested `model` and
        // the served `observed_model`, and they differ — the one shape on which
        // the two are ever both set and unequal.
        result.model = Some("gpt-5.5".into());
        result.observed_model = Some("gpt-5.5-mini".into());
    }
    result
}

/// oneharness's fall-through reason for a `[[fallback:ID|REASON]]` token, read
/// through oneharness's own serde spelling rather than a second copy of the
/// table — so a reason it renames stops this double instead of being invented.
fn fall_through_reason(token: &str) -> FallThroughReason {
    serde_json::from_value(serde_json::Value::String(token.to_string())).unwrap_or_else(|_| {
        emit_error(&format!(
            "`{token}` is not a oneharness fall-through reason (the double mirrors the real set)"
        ))
    })
}

/// oneharness's classified failure for a `[[fail:KIND]]` / fall-through token,
/// read through oneharness's own serde spelling like [`fall_through_reason`] —
/// so every kind the closed taxonomy declares (`model_mismatch` included) is
/// reachable here without a second copy of the table to fall behind.
fn failure_kind(token: &str) -> FailureKind {
    serde_json::from_value(serde_json::Value::String(token.to_string())).unwrap_or_else(|_| {
        emit_error(&format!(
            "`{token}` is not a oneharness failure_kind (the double mirrors the real taxonomy)"
        ))
    })
}

/// oneharness's terminal status for a `[[status:TOKEN]]` marker, read through
/// oneharness's own serde spelling like [`failure_kind`], so the double accepts
/// exactly the statuses the report declares.
fn status(token: &str) -> Status {
    serde_json::from_value(serde_json::Value::String(token.to_string()))
        .unwrap_or_else(|_| emit_error(&format!("`{token}` is not a oneharness run status")))
}

fn write_line(value: &Value) {
    write_raw(&format!("{value}\n"));
}

/// Write `text` to stdout as-is, flushed; a consumer that has gone is an error
/// this process reports and exits on, never a panic.
fn write_raw(text: &str) {
    let mut stdout = std::io::stdout();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .unwrap_or_else(|e| emit_error(&format!("could not write to stdout: {e}")));
}

/// Append oneharness's own per-attempt history lines for `results` to `path`.
///
/// These are `HistoryLine::Run` records in oneharness's event-sourced JSONL, so
/// onejudge reads them back with oneharness's own reader — the real format, not a
/// shape invented here. A fallen-through candidate gets a record with no timing
/// (it never reached the boundary a trace is measured between), exactly as
/// oneharness writes one.
fn write_history(path: &str, results: &[RunResult]) {
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(file) => file,
        Err(e) => emit_error(&format!("could not open history file {path}: {e}")),
    };
    for (index, result) in results.iter().enumerate() {
        let measured = matches!(result.status, Status::Ok) && result.failure_kind.is_none();
        let record = HistoryRecord {
            schema_version: oneharness_core::domain::history::SCHEMA_VERSION.into(),
            history_id: HistoryId::legacy(
                format!("{}-{index}-{}", result.harness_id, results.len()).as_bytes(),
            ),
            session: "fake".into(),
            name: "fake".into(),
            labels: HistoryLabels::default(),
            project: "/tmp".into(),
            timestamp: "2026-01-01T00:00:00Z".into(),
            harness: result.harness.clone(),
            variant: result.variant.clone(),
            harness_id: result.harness_id.clone(),
            model: result.model.clone(),
            observed_model: result.observed_model.clone(),
            prompt: "p".into(),
            permission_mode: PermissionMode::Default,
            status: result.status,
            exit_code: result.exit_code,
            duration_ms: measured.then_some(30),
            // Deliberately NOT the numbers on the result's own telemetry above.
            // Real oneharness writes the same measurement to both places, which is
            // exactly why a test could not otherwise tell which one onejudge read.
            // Since report schema `0.5` the result is the source and this file is
            // consulted for `history_id` alone, so a run that reported these
            // sentinels would be reading the side channel again.
            //
            // They still have to be a *coherent* record: oneharness validates its
            // own run lines on read (`model_ms + tool_ms <= duration_ms`, and a
            // non-empty `started_at`) and silently drops one that does not hold, so
            // an incoherent sentinel would take the `history_id` down with it.
            started_at: measured.then(|| "1999-09-09T09:09:09Z".to_string()),
            finished_at: measured.then(|| "1999-09-09T09:09:09.999Z".to_string()),
            model_ms: measured.then_some(20),
            tool_ms: measured.then_some(9),
            time_to_first_token_ms: measured.then_some(8),
            observed_tool_ms: None,
            text: result.text.clone(),
            text_source: result.text_source.clone(),
            usage: result.usage.clone(),
            session_id: result.session_id.clone(),
            events: result.events.clone(),
            failure_kind: result.failure_kind,
            work: result.work,
            error: None,
            startup: None,
            skills: Vec::new(),
            domain: None,
            text_chars: None,
        };
        let line = serde_json::to_string(&HistoryLine::Run(HistoryRunRecord::from_record(&record)))
            .unwrap_or_else(|e| emit_error(&format!("could not serialize a history record: {e}")));
        if writeln!(file, "{line}").is_err() {
            emit_error(&format!("could not append a history record to {path}"));
        }
    }
}

/// Publish `report` as the streamed protocol: one `event` envelope per tool event
/// the result carries, then the terminal `result` envelope — or whichever
/// deliberate protocol violation the `[[stream-*]]` markers asked for.
fn emit_stream(system: &str, report: &Value) {
    if system.contains("[[stream-bare]]") {
        // A run that declared streaming but degraded to the one buffered document.
        write_line(report);
        return;
    }
    if system.contains("[[stream-garbage]]") {
        write_raw("not json at all\n");
        return;
    }
    if system.contains("[[stream-reindex]]") {
        write_line(&json!({
            "type": "codex-reindex",
            "harness_id": "codex",
            "reindex": { "reason": "helper_timeout", "real_index_bytes": 1 },
        }));
    }
    let events = report["results"]
        .as_array()
        .and_then(|results| results.last())
        .and_then(|result| result["events"].as_array())
        .cloned()
        .unwrap_or_default();
    for event in &events {
        write_line(&json!({ "type": "event", "event": event }));
    }
    if system.contains("[[stream-unknown]]") {
        write_line(&json!({ "type": "progress", "pct": 50 }));
        return;
    }
    if system.contains("[[stream-truncate]]") {
        // Every event, then silence: the stream never reaches its terminal line.
        return;
    }
    if let Some(handle) = marker(system, "stream-descendant") {
        stream_until_the_consumer_leaves(handle);
    }
    #[cfg(unix)]
    if let Some(handle) = marker(system, "stream-silent-descendant") {
        idle_until_signalled(handle);
    }
    if let Some(path) = marker(system, "stream-wait") {
        wait_for(path);
    }
    write_line(&json!({ "type": "result", "report": report }));
    // Content after the terminal line, which the grammar `event* result EOF`
    // forbids however well-formed the line itself is.
    match marker(system, "stream-trailing") {
        Some("unknown") => write_line(&json!({ "type": "progress", "pct": 100 })),
        Some("event") => {
            write_line(&json!({ "type": "event", "event": tool_event(9, "ls") }));
        }
        Some("result") => write_line(&json!({ "type": "result", "report": report })),
        _ => {}
    }
    if system.contains("[[stream-then-fail]]") {
        // A well-formed stream from a process that then died on teardown.
        emit_error("deliberate non-zero exit after a complete stream");
    }
}

/// Block until `path` exists, so a test's own event handler is what releases the
/// terminal line. A build that buffered the events instead of publishing them
/// never creates it — the bounded wait then fails the run loudly rather than
/// hanging the suite forever.
fn wait_for(path: &str) {
    wait_for_path(path, "the streamed events never reached a live consumer");
}

/// The markers this worker turn reads under `[[later:PATH]]`: those before it on
/// the first turn, which leaves PATH behind, and those after it on every later one.
fn later_turns(system: &str, is_agent: bool) -> &str {
    let Some(path) = marker(system, "later").filter(|_| is_agent) else {
        return system;
    };
    let tag = format!("[[later:{path}]]");
    let (first, later) = system.split_once(&tag).unwrap_or((system, ""));
    if std::path::Path::new(path).exists() {
        return later;
    }
    std::fs::write(path, "")
        .unwrap_or_else(|e| emit_error(&format!("could not mark the first turn: {e}")));
    first
}

/// Block until `path` exists, failing loudly after 30s rather than hanging.
fn wait_for_path(path: &str, why: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !std::path::Path::new(path).exists() {
        if Instant::now() >= deadline {
            emit_error(&format!("timed out waiting for {path}: {why}"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Model oneharness's *cancellation* contract, which is what makes a cancelled
/// turn terminate the harness rather than orphan it.
///
/// Spawn the harness stand-in the way `oneharness_core::io::process` spawns every
/// harness — in its own process group, unreachable by anything onejudge signals —
/// then stream events until the consumer goes away. A failed write is the broken
/// pipe oneharness treats as `StreamStep::Stop`, and like oneharness's
/// `Finish::Terminate` this tears the harness down before exiting. A consumer that
/// kills this process instead never gets here, and leaves the stand-in running.
fn stream_until_the_consumer_leaves(handle: &str) -> ! {
    let mut harness = spawn_harness(handle);
    let mut index = 0usize;
    // The consumer's break reaches us only as a failed write, so keep publishing.
    while write_line_checked(&json!({ "type": "event", "event": tool_event(index, "sleep 600") }))
        .is_ok()
    {
        index += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = harness.kill();
    let _ = harness.wait();
    std::process::exit(0);
}

/// Model oneharness's cancellation contract for the case a broken pipe cannot
/// reach: a harness that produces **no output at all**.
///
/// Real `oneharness run` (v0.6.9+) installs SIGINT/SIGTERM handlers and polls for
/// cancellation on its own time slice, so it notices even while the harness it is
/// reading from says nothing — and then reaps the tree through `Finish::Terminate`.
/// This models exactly that, and deliberately models nothing else: after the single
/// event above it **never touches stdout again**, so the closed-pipe short-circuit
/// [`stream_until_the_consumer_leaves`] relies on is unobservable here, just as it
/// is for a real silent harness. A consumer that kills this process instead of
/// signalling it never runs the teardown, and the stand-in outlives the turn.
#[cfg(unix)]
fn idle_until_signalled(handle: &str) -> ! {
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Err(e) = signal_hook::flag::register(signal_hook::consts::SIGTERM, cancelled.clone()) {
        emit_error(&format!("could not install the cancellation handler: {e}"));
    }
    let mut harness = spawn_harness(handle);
    // One event, published only once the stand-in is live, so the consumer's sink
    // has something to cancel on *and* a running descendant to assert against.
    // After this line stdout is never touched again.
    write_line(&json!({ "type": "event", "event": tool_event(0, "sleep 600") }));
    // Bounded so a *failing* test cannot leak an immortal process onto a runner.
    // Far longer than any assertion window, so it can never make a failure pass.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cancelled.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = harness.kill();
    let _ = harness.wait();
    std::process::exit(0);
}

/// Spawn a harness stand-in that **outlives this process** and stays in this
/// process's own OS process group.
///
/// This is the descendant an embedder's group has to reach: nothing here ever
/// terminates it, and by the time onejudge's cancellation runs, the `oneharness`
/// process that created it may already be gone. The only handle left on it is the
/// group it inherited — which exists only if an embedder's
/// [`SpawnHook`](onejudge::SpawnHook) made one. Deliberately NOT `detach`ed, for
/// exactly that reason: this models a descendant inside the tree, not the
/// harness's own new group that [`spawn_harness`] models.
///
/// Its own 60s deadline (see [`run_descendant`]) is hygiene only — far longer than
/// any assertion window, so a failing test leaks nothing but can never pass.
fn orphan_harness(handle: &str) {
    let _ = std::fs::remove_file(handle);
    let exe = std::env::current_exe().unwrap_or_else(|e| emit_error(&format!("current exe: {e}")));
    // The `Child` is dropped, not waited on: dropping it does not kill the process,
    // which is the point — it must survive this process, as a real harness does.
    // Waiting here would defeat the whole marker, so the lint is wrong for this one
    // site; the stand-in's own 60s deadline keeps it from leaking onto a runner.
    #[allow(
        clippy::zombie_processes,
        reason = "the stand-in must OUTLIVE this process; that is what the marker models"
    )]
    std::process::Command::new(exe)
        .arg("--descendant")
        .arg(handle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // It outlives this process by design, so it must not write into the
        // profile set `cargo llvm-cov` merges when the suite ends.
        .envs(detached_profile())
        .spawn()
        .unwrap_or_else(|e| emit_error(&format!("could not spawn the harness stand-in: {e}")));
    wait_for_path(handle, "the harness stand-in never published its handle");
}

/// Re-exec this binary as the harness stand-in and block until it has published
/// its handle. No inherited pipes: a stand-in holding the consumer's stdout or
/// stderr would keep them from ever reaching EOF.
fn spawn_harness(handle: &str) -> std::process::Child {
    let _ = std::fs::remove_file(handle);
    let exe = std::env::current_exe().unwrap_or_else(|e| emit_error(&format!("current exe: {e}")));
    let mut command = std::process::Command::new(exe);
    command
        .arg("--descendant")
        .arg(handle)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Detached and expected to outlive a cancelled turn, so its profile goes
        // out of the set `cargo llvm-cov` merges.
        .envs(detached_profile());
    detach(&mut command);
    let child = command
        .spawn()
        .unwrap_or_else(|e| emit_error(&format!("could not spawn the harness stand-in: {e}")));
    wait_for_path(handle, "the harness stand-in never published its handle");
    child
}

/// Put `command` in its own process group, exactly as oneharness does for a
/// harness, so no signal aimed at this process or its group can reach it.
#[cfg(unix)]
fn detach(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

/// The Windows equivalent: a new process group, detached from the parent's.
#[cfg(windows)]
fn detach(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
}

/// The harness stand-in: publish `<pid> <port>`, then idle on a listening socket
/// so a test can ask from the outside whether this process is still running.
///
/// The self-imposed deadline is hygiene, not behaviour: a *failing* cancellation
/// test must not leak an immortal process onto a CI runner. It is far longer than
/// any assertion window, so it can never make a failing test pass.
fn run_descendant(handle: &str) -> ! {
    // Before the handle, so a test that waits on the handle can read this without
    // racing it.
    publish_profile(handle);
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| emit_error(&format!("{e}")));
    let port = listener
        .local_addr()
        .unwrap_or_else(|e| emit_error(&format!("{e}")))
        .port();
    listener
        .set_nonblocking(true)
        .unwrap_or_else(|e| emit_error(&format!("{e}")));
    // Publish via rename so a reader never sees a half-written handle.
    let staged = format!("{handle}.staging");
    let _ = std::fs::write(&staged, format!("{} {port}", std::process::id()));
    let _ = std::fs::rename(&staged, handle);
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        // Answering at all is the liveness signal; the connection itself is not.
        drop(listener.accept());
        std::thread::sleep(Duration::from_millis(10));
    }
    std::process::exit(0);
}

/// Like [`write_line`], but reports a broken pipe instead of panicking on it —
/// the signal a consumer that closed the stream is meant to deliver.
fn write_line_checked(value: &Value) -> std::io::Result<()> {
    let out = format!("{value}\n");
    let mut stdout = std::io::stdout();
    stdout.write_all(out.as_bytes())?;
    stdout.flush()
}

/// A failure of this process itself exits 2, oneharness's own usage/spawn-error
/// code; a *harness* failure is reported in the JSON instead, as real oneharness
/// reports it.
fn emit_error(message: &str) -> ! {
    eprintln!("fake-oneharness: {message}");
    std::process::exit(2);
}

/// Scaffold a starter config file, mirroring `oneharness init [PATH] [--force]`:
/// refuse to clobber an existing file without `--force`, else write a minimal
/// valid toml and print the confirmation line the real CLI emits.
fn run_init(args: &[String]) -> ! {
    let mut force = false;
    let mut path = None;
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            flag if flag.starts_with("--") => {
                emit_error(&format!(
                    "`init` does not take `{flag}` (it takes [PATH] [--force])"
                ));
            }
            positional if path.is_none() => path = Some(positional.to_string()),
            extra => emit_error(&format!("`init` takes one PATH, not also `{extra}`")),
        }
    }
    let path = path.unwrap_or_else(|| "oneharness.toml".to_string());
    if std::path::Path::new(&path).exists() && !force {
        eprintln!("{path} already exists (use --force to overwrite)");
        std::process::exit(1);
    }
    if std::fs::write(&path, "harnesses = [\"claude-code\"]\n").is_err() {
        eprintln!("could not write {path}");
        std::process::exit(1);
    }
    println!("wrote {path}");
    std::process::exit(0);
}

/// How one `oneharness run` flag takes its argument, as oneharness declares it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Arity {
    /// `--flag VALUE` (repeatable flags too: each occurrence carries one value).
    Value,
    /// `--flag`, alone.
    Switch,
}

/// Every flag `oneharness run` accepts and how it takes its argument — read from
/// `oneharness_core::domain::capability::CAPABILITIES`, the declaration oneharness
/// reconciles against its own clap tree, rather than restated here: a flag the
/// released CLI drops or renames is one this double refuses in the same release.
fn run_flags() -> HashMap<&'static str, Arity> {
    use oneharness_core::domain::capability::{FlagKind, CAPABILITIES};
    let mut flags = HashMap::new();
    for capability in CAPABILITIES.iter().filter(|c| c.argv == ["run"]) {
        for binding in capability.bindings {
            match binding.kind {
                FlagKind::Value(flag) | FlagKind::Repeated(flag) | FlagKind::KeyValue(flag) => {
                    flags.insert(flag, Arity::Value);
                }
                FlagKind::Switch(flag) => {
                    flags.insert(flag, Arity::Switch);
                }
                FlagKind::Positional | FlagKind::Trailing | FlagKind::Window(_) => {}
            }
        }
        // A flag the capability always emits is followed by its value when it
        // takes one (`--format json`), and stands alone when it does not.
        for (at, token) in capability.always.iter().enumerate() {
            if token.starts_with("--") {
                let takes_value = capability
                    .always
                    .get(at + 1)
                    .is_some_and(|next| !next.starts_with("--"));
                flags.insert(
                    token,
                    if takes_value {
                        Arity::Value
                    } else {
                        Arity::Switch
                    },
                );
            }
        }
        // The flags no SDK option renders are the run's on/off switches.
        for uncovered in capability.uncovered {
            flags.entry(uncovered.flag).or_insert(Arity::Switch);
        }
    }
    flags
}

/// The flags one `oneharness run` invocation was given, by arity: a value flag
/// keeps every value it was given, in order; a switch is only present or not.
struct RunArgs {
    values: HashMap<&'static str, Vec<String>>,
    switches: std::collections::HashSet<&'static str>,
}

impl RunArgs {
    /// The value `flag` was given (the last, for a repeated flag), if any.
    fn value(&self, flag: &str) -> Option<&str> {
        self.values
            .get(flag)
            .and_then(|all| all.last())
            .map(String::as_str)
    }

    fn values(&self, flag: &str) -> &[String] {
        self.values.get(flag).map_or(&[], Vec::as_slice)
    }

    fn switch(&self, flag: &str) -> bool {
        self.switches.contains(flag)
    }
}

/// Parse `oneharness run`'s argv against the flags the real CLI declares, refusing
/// whatever it would refuse — an unknown flag, a value flag with no value (or
/// another flag where its value belongs), a stray positional — so an invalid
/// invocation onejudge might build is caught here instead of slipping through a
/// lenient double.
fn parse_flags() -> RunArgs {
    let declared = run_flags();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(("run", args)) = args.split_first().map(|(verb, rest)| (verb.as_str(), rest)) else {
        emit_error("the scripted mode serves `oneharness run` only");
    };
    let mut parsed = RunArgs {
        values: HashMap::new(),
        switches: std::collections::HashSet::new(),
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some((&flag, &arity)) = declared.get_key_value(arg.as_str()) else {
            emit_error(&if arg.starts_with("--") {
                format!("unrecognized flag `{arg}` (the fake mirrors `oneharness run`)")
            } else {
                format!("unexpected argument `{arg}` (the fake mirrors `oneharness run`)")
            });
        };
        match arity {
            Arity::Switch => {
                parsed.switches.insert(flag);
            }
            Arity::Value => {
                let value = args
                    .next()
                    .filter(|value| !value.starts_with("--"))
                    .unwrap_or_else(|| emit_error(&format!("{flag} needs a value")));
                parsed.values.entry(flag).or_default().push(value.clone());
            }
        }
    }
    parsed
}

fn usage(text: &str) -> Usage {
    // Deterministic prompt-cache counts so the e2e suite can prove they flow from
    // the oneharness report through the typed reader into the transcript usage.
    Usage {
        input_tokens: Some(text.len() as u64),
        output_tokens: Some(1),
        cache_read_tokens: Some(7),
        cache_write_tokens: Some(2),
        cost_usd: None,
    }
}

/// One normalized tool call, in oneharness's own event shape.
fn tool_event(index: usize, command: &str) -> ActionEvent {
    ActionEvent {
        kind: "tool_call".into(),
        name: Some("bash".into()),
        input: Some(json!({ "command": command })),
        output: None,
        index,
        tool_call_id: None,
        started_at: None,
        finished_at: None,
        duration_ms: None,
        status: None,
        timing_source: None,
        category: None,
        chars: None,
    }
}

/// Only the first occurrence counts; the repeatable markers are read by
/// [`activity`] instead.
fn marker<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("[[{name}:");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    rest.find("]]").map(|end| &rest[..end])
}

fn respond_result(
    system: &str,
    session: Option<&str>,
    mock: Option<&str>,
    prompt: &str,
) -> RunResult {
    if let Some(kind) = marker(system, "fail") {
        let mut result = base_result(HARNESS);
        result.status = Status::Nonzero;
        result.exit_code = Some(1);
        result.failure_kind = Some(failure_kind(kind));
        result.failure_kind_source = Some("stderr".into());
        result.error = Some(format!("fake harness failure ({kind})"));
        return result;
    }
    if let Some(token) = marker(system, "status") {
        // A terminal status that carries NO failure_kind — a timeout, an
        // unspawnable binary, a candidate that never ran.
        let mut result = base_result(HARNESS);
        result.status = status(token);
        result.exit_code = None;
        result.error = Some(format!("fake harness ended with status `{token}`"));
        return result;
    }
    // Echo the caller-owned session name back as the reply, so the e2e suite can
    // observe that the engine threaded one name across the real subprocess.
    if system.contains("[[echo-session]]") {
        return ok_result(session.unwrap_or("no-session").to_string(), prompt);
    }
    // Same trick for the deterministic-harness passthrough: reply with the
    // `--mock-harness` ids this process was actually spawned with, so the e2e
    // asserts against the real argv of a real subprocess.
    if system.contains("[[echo-mock-harness]]") {
        return ok_result(mock.unwrap_or("none").to_string(), prompt);
    }
    let reply = marker(system, "reply")
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "echo: {}",
                prompt.trim().chars().take(60).collect::<String>()
            )
        });
    let mut result = ok_result(reply, prompt);
    let events = activity(system);
    if !events.is_empty() {
        result.events = Some(events);
        result.events_source = Some("stream-json:content-blocks".into());
    }
    result
}

/// The events the `[[event:CMD]]`, `[[say:TEXT]]` and `[[think:TEXT]]` markers in
/// `system` script, in the order they appear: a `bash` tool call, the worker's own
/// `message`, and its `reasoning`, each indexed by its position in the run as
/// oneharness indexes every kind.
fn activity(system: &str) -> Vec<ActionEvent> {
    let mut found: Vec<(usize, Activity, &str)> = Vec::new();
    for kind in Activity::ALL {
        let open = format!("[[{}:", kind.marker());
        let mut from = 0;
        while let Some(at) = system[from..].find(&open) {
            let start = from + at + open.len();
            let Some(end) = system[start..].find("]]") else {
                break;
            };
            found.push((from + at, kind, &system[start..start + end]));
            from = start + end;
        }
    }
    found.sort_by_key(|(at, ..)| *at);
    found
        .into_iter()
        .enumerate()
        .map(|(index, (_, kind, text))| match kind {
            Activity::Event => tool_event(index, text),
            Activity::Say | Activity::Think => ActionEvent {
                kind: if matches!(kind, Activity::Say) {
                    "message"
                } else {
                    "reasoning"
                }
                .into(),
                name: None,
                input: None,
                output: Some(text.into()),
                ..tool_event(index, "")
            },
        })
        .collect()
}

/// One kind of scripted activity, named by the marker that scripts it.
#[derive(Clone, Copy)]
enum Activity {
    /// `[[event:CMD]]`: a `bash` tool call.
    Event,
    /// `[[say:TEXT]]`: the worker's own message.
    Say,
    /// `[[think:TEXT]]`: its reasoning.
    Think,
}

impl Activity {
    const ALL: [Activity; 3] = [Activity::Event, Activity::Say, Activity::Think];

    fn marker(self) -> &'static str {
        match self {
            Activity::Event => "event",
            Activity::Say => "say",
            Activity::Think => "think",
        }
    }
}

/// Build a judge verdict as the harness reply text, deciding `true` iff the
/// criterion appears in the transcript portion of the prompt (events included).
fn judge_text(prompt: &str) -> String {
    let criterion = prompt
        .lines()
        .find_map(|l| l.strip_prefix("Criterion: "))
        .unwrap_or_else(|| emit_error("a judge prompt with no `Criterion:` line"))
        .trim()
        .to_lowercase();
    let transcript = prompt
        .split("lines):\n")
        .nth(1)
        .and_then(|after| after.split("\n\n").next())
        .unwrap_or_else(|| emit_error("a judge prompt with no `Transcript (… lines):` section"))
        .to_lowercase();
    let matched = !criterion.is_empty() && transcript.contains(&criterion);

    if prompt.contains("Score how well") {
        let Scale { min, max } = parse_scale(prompt);
        let value = if matched { max } else { min };
        format!("{{\"value\": {value}, \"reason\": \"fake numeric\"}}")
    } else {
        format!("{{\"value\": {matched}, \"reason\": \"fake boolean\"}}")
    }
}

fn supervisor_text(prompt: &str) -> String {
    // A redirect ends the turn and reopens the next one carrying the correction, so
    // what comes back answers the correction — prose, where the contract wants one
    // JSON object. The double answers exactly that, until the re-ask arrives naming
    // what was unusable, so a build that did not re-ask never gets a usable answer.
    // `[[redirected-always]]` never recovers, so the bounded re-ask is spent and
    // the run settles — never fails: the harness delivered every turn.
    if prompt.contains("[[redirected-always]]")
        || (prompt.contains("[[redirected]]")
            && !prompt.contains("Your previous answer did not parse"))
    {
        return "Understood — I have taken the correction into account.".into();
    }
    // The supervisor that judges the work incomplete and then says nothing about
    // what to do next — the answer that used to abort the whole run.
    // `[[supervisor-silent-once]]` answers that way until the re-ask arrives
    // carrying its correction, so a build that re-asked without saying what was
    // wrong (or did not re-ask at all) never gets the usable answer.
    let corrected = prompt.contains("previous answer said the work was NOT complete");
    if prompt.contains("[[supervisor-silent]]")
        || (prompt.contains("[[supervisor-silent-once]]") && !corrected)
    {
        return "{\"completion\":false,\"reason\":\"cannot say what comes next\"}".into();
    }
    if prompt.contains("[[supervisor-silent-once]]") {
        return "{\"completion\":false,\"message\":\"Run the integration suite too.\",\"reason\":\"corrected\"}".into();
    }
    // The supervisor that argues in prose where the contract wants an object — the
    // measured answer, verbatim in shape. `[[supervisor-prose-once]]` keeps arguing
    // until the re-ask names what was unusable and where an argument belongs, so
    // a build that re-asked with the wrong note (or none) never gets the decision.
    let told_shape = prompt.contains("Your previous answer could not be used");
    if prompt.contains("[[supervisor-prose]]")
        || (prompt.contains("[[supervisor-prose-once]]") && !told_shape)
    {
        return "I'm checking the committed tree and the exact documentation/test evidence \
                against the amended scope. The node is not done: the documentation check \
                has one failure, likely the stale anchor in docs/cli.md."
            .into();
    }
    if prompt.contains("[[supervisor-prose-once]]") {
        return "{\"completion\":false,\"message\":\"Fix the stale anchor in docs/cli.md.\",\"reason\":\"the documentation check has one failure\"}".into();
    }
    let criterion = prompt
        .split("Completion criterion:\n")
        .nth(1)
        .and_then(|s| s.split("\n\n").next())
        .unwrap_or("")
        .to_lowercase();
    let transcript = prompt
        .split("never raw dumps):\n")
        .nth(1)
        .and_then(|s| s.split("\n\nJudge-side").next())
        .unwrap_or("")
        .to_lowercase();
    if !criterion.is_empty() && transcript.contains(&criterion) {
        "{\"completion\":true,\"reason\":\"fake supervisor found criterion\"}".into()
    } else {
        "{\"completion\":false,\"message\":\"Understood — please continue.\",\"reason\":\"not complete\"}".into()
    }
}

/// A numeric judge's scale: finite bounds, `min` no greater than `max`.
struct Scale {
    min: f64,
    max: f64,
}

/// Parse the scale out of the numeric judge prompt's `scale from X to Y` phrase.
/// A numeric prompt that does not state a usable scale is a broken producer, so
/// it is refused rather than scored on a scale this double made up.
fn parse_scale(prompt: &str) -> Scale {
    let Some(tail) = prompt.split("scale from ").nth(1) else {
        emit_error("a numeric judge prompt with no `scale from X to Y`");
    };
    // Shape: "<min> to <max> (inclusive)."
    let tokens: Vec<&str> = tail.split_whitespace().collect();
    let bound = |at: usize| -> f64 {
        tokens
            .get(at)
            .and_then(|t| t.trim_end_matches(['.', ',']).parse().ok())
            .unwrap_or_else(|| {
                emit_error(&format!("the numeric scale `{tail:.40}` does not parse"))
            })
    };
    if tokens.get(1) != Some(&"to") {
        emit_error(&format!("the numeric scale `{tail:.40}` is not `X to Y`"));
    }
    let (min, max) = (bound(0), bound(2));
    if !(min.is_finite() && max.is_finite() && min <= max) {
        emit_error(&format!("the numeric scale {min} to {max} is not a range"));
    }
    Scale { min, max }
}

/// Out-of-band turn control, modelled with **oneharness's own** control values:
/// the same socket path, the same registry-declared mechanism, the same request
/// and response frames, and the same session record `oneharness interrupt` reads
/// before it dials. Nothing about the address is invented here, which is what
/// makes the e2e's "the reported address is the turn's address" claim mean
/// something.
///
/// What is *not* oneharness's own any more is the listener's state machine; see
/// `run_server`.
///
/// The store lives wherever the run's `[[control-store:DIR]]` marker says. A real
/// oneharness falls back to the platform state dir; the double refuses to, because
/// a test must never write into the developer's own session store.
///
/// `[[control-unsupported]]` refuses the ask the way a harness with no control
/// mechanism does, and `[[control-linger:SINK]]` hands the socket to a child that
/// outlives the report — the only way an out-of-process interrupt can reach the
/// turn the report just named.
mod control {
    use oneharness_core::domain::control::{
        socket_path, AbsolutePath, ControlEvent, ControlReport, ControlShape, ControlVerb,
    };
    use oneharness_core::domain::harness::{self, HarnessIdentity};
    use oneharness_core::errors::OneharnessError;
    use oneharness_core::io::session as session_io;

    use super::{detached_profile, emit_error, marker, wait_for_path, HARNESS};
    // Only the Unix-only control server and lingering harness publish a profile.
    #[cfg(unix)]
    use super::publish_profile;

    /// Refuse a control ask the way `oneharness run` refuses one — a usage error
    /// on stderr before anything spawns, in oneharness's own words, so onejudge's
    /// degradation is matched against the real text rather than a paraphrase.
    pub fn validate(session: Option<&str>, system: &str) {
        if session.is_none() {
            refuse(&OneharnessError::ControlNeedsSession);
        }
        if marker(system, "control-store").is_none() {
            emit_error("a controlled run needs [[control-store:DIR]]");
        }
        if let Some(id) = marker(system, "control-unsupported") {
            refuse(&OneharnessError::ControlUnsupported {
                id: id.to_string(),
                supported: control_capable_ids(),
            });
        }
        if !cfg!(unix) {
            refuse(&OneharnessError::ControlPlatform);
        }
    }

    /// Open the socket for this turn and report where it is, binding the session
    /// handle to `ran` — the identity that actually did the turn, which in a
    /// fallback chain is not the first candidate.
    pub fn open(session: &str, cwd: &str, ran: &str, system: &str) -> ControlReport {
        let dir = std::path::PathBuf::from(
            marker(system, "control-store")
                .unwrap_or_else(|| emit_error("validate refuses a controlled run with no store")),
        );
        std::fs::create_dir_all(dir.join("control"))
            .unwrap_or_else(|e| emit_error(&format!("could not create the control dir: {e}")));
        let dir = std::fs::canonicalize(&dir)
            .unwrap_or_else(|e| emit_error(&format!("could not resolve the session store: {e}")));
        write_session_record(&dir, cwd, ran, session);

        let socket = socket_path(&dir, session).unwrap_or_else(|too_long| {
            emit_error(&format!(
                "control socket address `{}` is {} bytes, past this platform's {}-byte limit",
                too_long.path().display(),
                too_long.bytes(),
                too_long.limit()
            ))
        });
        match marker(system, "control-linger") {
            Some(sink) => spawn_server(&socket, sink),
            None => bind_here(&socket),
        }
        ControlReport {
            socket: AbsolutePath::new(&socket)
                .unwrap_or_else(|e| emit_error(&format!("control socket path: {e}"))),
            mechanism: shape(),
            interrupts: served_redirect(system),
            // The stand-in serves no Codex turn, so none ran on a shared server.
            app_server: None,
        }
    }

    /// The record oneharness writes when a redirection was committed with the
    /// abort — `[[redirected]]` — versus the empty list an uninterrupted turn
    /// reports. Built from oneharness's own `ControlEvent`, so onejudge's read of
    /// it is a read of the real shape.
    fn served_redirect(system: &str) -> Vec<ControlEvent> {
        if !(system.contains("[[redirected]]") || system.contains("[[redirected-always]]")) {
            return Vec::new();
        }
        vec![ControlEvent::Served {
            verb: ControlVerb::Interrupt,
            at: "2026-01-01T00:00:00.010Z".parse().unwrap_or_else(|e| {
                super::emit_error(&format!("the scripted control instant does not parse: {e}"))
            }),
            redirected: true,
        }]
    }

    /// The mechanism the registry declares for the harness this double claims to
    /// be — read off oneharness rather than named here, so a registry change that
    /// took Claude Code's control away fails the suite instead of passing it.
    fn shape() -> ControlShape {
        harness::by_id(HARNESS)
            .and_then(|spec| spec.control)
            .unwrap_or_else(|| emit_error("the registry declares no control for this harness"))
    }

    fn control_capable_ids() -> String {
        harness::all()
            .iter()
            .filter(|spec| spec.control.is_some())
            .map(|spec| spec.id)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Write the record `oneharness interrupt` reads to decide, before dialling,
    /// whether this session's harness can be interrupted at all — bound to the
    /// identity that ran, exactly as `finalize_session` binds it.
    fn write_session_record(dir: &std::path::Path, cwd: &str, ran: &str, session: &str) {
        let project = std::path::Path::new(cwd);
        let identity: HarnessIdentity = ran
            .parse()
            .unwrap_or_else(|e| emit_error(&format!("`{ran}` is not a harness identity: {e}")));
        let path = session_io::session_path(dir, project, session);
        session_io::write(
            &path,
            project,
            &identity,
            session,
            &format!("native-{session}"),
            None,
        )
        .unwrap_or_else(|e| emit_error(&format!("could not write the session record: {e}")));
    }

    #[cfg(unix)]
    fn bind_here(socket: &std::path::Path) {
        let listener = oneharness_core::io::control::bind(socket, shape())
            .unwrap_or_else(|e| emit_error(&format!("could not bind {}: {e}", socket.display())));
        // The socket has to stay addressable for as long as this process is the
        // run: dropping the listener unlinks it, and a report naming a socket that
        // is already gone is precisely the address bug this double exists to
        // catch. Handing its lifetime to process exit is where a real run's ends.
        std::mem::forget(listener);
    }

    #[cfg(not(unix))]
    fn bind_here(_socket: &std::path::Path) {
        emit_error("validate refuses --control off unix");
    }

    /// Hand the socket to a child, so it survives this process and an interrupt
    /// sent *after* the report can still reach a live turn.
    fn spawn_server(socket: &std::path::Path, sink: &str) {
        let _ = std::fs::remove_file(socket);
        let exe =
            std::env::current_exe().unwrap_or_else(|e| emit_error(&format!("current exe: {e}")));
        #[allow(
            clippy::zombie_processes,
            reason = "the server must OUTLIVE this process; that is what the marker models"
        )]
        std::process::Command::new(exe)
            .arg("--control-server")
            .arg(socket)
            .arg(sink)
            // No inherited pipes: a server holding this process's stdout or stderr
            // would keep them from ever reaching EOF, and the consumer waiting on
            // them would block for the server's whole lifetime.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .envs(detached_profile())
            .spawn()
            .unwrap_or_else(|e| emit_error(&format!("could not spawn the control server: {e}")));
        wait_for_path(
            &socket.display().to_string(),
            "the control server never bound its socket",
        );
    }

    /// The lingering control server: a live turn behind the run's socket, serving
    /// one request and then leaving.
    ///
    /// The "turn" is a child holding an open stdin, because that is what the
    /// stdin-borne mechanism aborts — with no turn in flight a real run answers
    /// `no_active_turn`, and the e2e would prove nothing.
    ///
    /// **Why this serves the socket itself.** It used to hand the whole exchange to
    /// `oneharness_core::io::control::bind` and let oneharness's own listener answer.
    /// oneharness 0.8.0 made the mechanism *late-bound* — `ControlHandle::bind` and
    /// its `Binding` are `pub(crate)`, set only as a candidate takes the turn — so a
    /// listener an external crate binds has no mechanism and refuses every interrupt
    /// `no_active_turn`. Until that binding is reachable from outside the crate (see
    /// `docs/oneharness-library.md`), a stand-in for `oneharness run --control` has
    /// to answer for itself. Every value on the wire is still oneharness's own
    /// declaration — `parse_request`, `ControlResponse`, `interrupt_frame`,
    /// `prompt_frame` — so only the state machine is local, never the protocol.
    #[cfg(unix)]
    pub fn run_server(socket: &str, sink: &str) -> ! {
        use std::io::{BufRead, Write};
        use std::os::unix::net::UnixListener;
        use std::time::{Duration, Instant};

        // Before the socket it publishes, so a test that waits on the socket can
        // read this without racing it.
        publish_profile(socket);

        use oneharness_core::domain::control::{
            interrupt_frame, parse_request, prompt_frame, ControlResponse,
        };

        let exe =
            std::env::current_exe().unwrap_or_else(|e| emit_error(&format!("current exe: {e}")));
        let mut turn = std::process::Command::new(exe)
            .arg("--control-harness")
            .arg(sink)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // Said explicitly even though this process already runs under the
            // redirect it would inherit: the rule is "every detached spawn", and a
            // site that relies on its parent's environment is one refactor away
            // from being the next site that leaks a profile into the merge.
            .envs(detached_profile())
            .spawn()
            .unwrap_or_else(|e| emit_error(&format!("could not spawn the turn stand-in: {e}")));
        let mut stdin = turn
            .stdin
            .take()
            .unwrap_or_else(|| emit_error("the turn stand-in has no stdin"));

        let listener = UnixListener::bind(socket)
            .unwrap_or_else(|e| emit_error(&format!("could not bind {socket}: {e}")));
        // Non-blocking accept against a deadline: a supervisor that never dials must
        // leave this process exiting rather than holding the address forever.
        listener
            .set_nonblocking(true)
            .unwrap_or_else(|e| emit_error(&format!("could not poll {socket}: {e}")));
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut client = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        // Nobody came to redirect it: end the turn and its socket.
                        let _ = turn.kill();
                        let _ = std::fs::remove_file(socket);
                        std::process::exit(0);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => emit_error(&format!("could not accept on {socket}: {e}")),
            }
        };
        client
            .set_nonblocking(false)
            .unwrap_or_else(|e| emit_error(&format!("could not read {socket}: {e}")));

        let mut line = String::new();
        let _ = std::io::BufReader::new(
            client
                .try_clone()
                .unwrap_or_else(|e| emit_error(&format!("could not read {socket}: {e}"))),
        )
        .read_line(&mut line);
        // The abort lands first and the redirection rides it, exactly the order the
        // run's own driver writes them in: a message written before the abort would
        // join the turn being cancelled instead of replacing it.
        let response = match parse_request(&line) {
            Ok(request) => {
                if let Some(frame) = interrupt_frame(shape(), "1") {
                    let _ = writeln!(stdin, "{}", frame.trim_end());
                }
                match request.input() {
                    Some(input) => {
                        if let Some(frame) = prompt_frame(shape(), input.as_str()) {
                            let _ = writeln!(stdin, "{}", frame.trim_end());
                        }
                        let _ = stdin.flush();
                        ControlResponse::redirected(shape())
                    }
                    None => {
                        let _ = stdin.flush();
                        ControlResponse::served(shape())
                    }
                }
            }
            // A frame this version cannot parse is refused loudly rather than
            // being mistaken for an interrupt — `serve_connection`'s own answer.
            Err(error) => ControlResponse::refused(
                error,
                oneharness_core::domain::control::ControlReason::Unsupported,
            ),
        };
        let _ = client.write_all(response.to_line().as_bytes());
        let _ = client.flush();

        // One request, then leave — a supervisor's correction is the whole point,
        // and a server that outlived it would hold the address against the next run.
        drop(client);
        drop(listener);
        let _ = std::fs::remove_file(socket);
        // Closing the turn's stdin is what lets the stand-in reach EOF and exit.
        drop(stdin);
        let _ = turn.wait();
        std::process::exit(0);
    }

    /// The turn stand-in: append every frame written into the live turn's stdin to
    /// the sink, so the e2e can assert what actually reached the harness.
    #[cfg(unix)]
    pub fn run_harness(sink: &str) -> ! {
        use std::io::{BufRead, Write};

        // Before the first frame it appends, so a test that waits on the sink's
        // contents can read this without racing it.
        publish_profile(sink);
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(sink)
            .unwrap_or_else(|e| emit_error(&format!("could not open the sink {sink}: {e}")));
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        std::process::exit(0);
    }

    /// oneharness's own rendering of a refusal, on stderr, with its usage exit code.
    fn refuse(err: &OneharnessError) -> ! {
        eprintln!("oneharness: error: {err}");
        std::process::exit(2);
    }
}

/// The delegating mode: see this binary's module docs.
mod engine {
    use std::io::Read as _;
    use std::path::{Path, PathBuf};

    use oneharness_core::domain::events::ActionEvent;
    use oneharness_core::domain::mode::PermissionMode;
    use oneharness_core::domain::report::RunStreamEnvelope;
    use oneharness_core::io::cancel::CancelToken;
    use oneharness_core::io::run::{
        run as run_engine, EventSink, RunBegun, RunControls, RunRequest, SinkStep,
    };

    use super::emit_error;

    /// Set (to anything) to delegate to the linked engine instead of scripting.
    pub(super) const ENGINE_ENV: &str = "ONEJUDGE_FAKE_ONEHARNESS_ENGINE";

    /// Set to a path to append each argv this mode is spawned with, one JSON
    /// array per line — what onejudge asked oneharness for, recorded before the
    /// engine sees it.
    pub(super) const ARGV_LOG_ENV: &str = "ONEJUDGE_FAKE_ONEHARNESS_ARGV_LOG";

    /// Serve `run` or `config` through the linked engine, and exit with what it
    /// decided.
    pub(super) fn run(argv: &[String]) -> ! {
        if let Some(log) = std::env::var_os(ARGV_LOG_ENV) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
                .unwrap_or_else(|e| emit_error(&format!("could not open the argv log: {e}")));
            let line = serde_json::Value::from(argv.to_vec()).to_string();
            // One write per line: concurrent panel judges append to the same log.
            file.write_all(format!("{line}\n").as_bytes())
                .unwrap_or_else(|e| emit_error(&format!("could not write the argv log: {e}")));
        }
        match argv.first().map(String::as_str) {
            Some("run") => run_turn(&argv[1..]),
            Some("config") => explain(&argv[1..]),
            other => emit_error(&format!(
                "the engine mode serves `run` and `config`, not {other:?}"
            )),
        }
    }

    /// `oneharness run`, for the flags onejudge passes, each mapped onto the
    /// `RunRequest` field the real CLI fills from it. A flag oneharness does not
    /// declare (`super::run_flags`) is refused as the real CLI refuses it, and so
    /// is a declared one onejudge never passes: the double cannot quietly accept a
    /// flag, or a flag in a value's place, that the real CLI would reject.
    fn run_turn(args: &[String]) -> ! {
        let declared = super::run_flags();
        let mut request = RunRequest::default();
        let mut stream = false;
        let mut i = 0;
        while i < args.len() {
            let flag = args[i].as_str();
            if !declared.contains_key(flag) {
                emit_error(&format!(
                    "unrecognized flag `{flag}` (the fake mirrors `oneharness run`)"
                ));
            }
            let mut value = || -> String {
                i += 1;
                args.get(i)
                    .filter(|value| !value.starts_with("--"))
                    .cloned()
                    .unwrap_or_else(|| emit_error(&format!("{flag} needs a value")))
            };
            match flag {
                "--format" => {
                    let format = value();
                    if format != "json" {
                        emit_error(&format!("`--format {format}` is not machine-readable"));
                    }
                }
                "--compact" => {}
                "--events" => request.events = true,
                "--history" => request.history = Some(true),
                "--history-name" => request.history_name = Some(value()),
                // Repeatable, one `KEY=VALUE` per flag, as on the real CLI.
                "--history-label" => request.history_label.push(value()),
                "--system" => request.system = Some(value()),
                // Repeatable, in layering order, as on the real CLI.
                "--config" => request.config.push(PathBuf::from(value())),
                "--mock-harness" => request.mock_harness.push(value()),
                "--require-skill" => request.required_skills.push(value()),
                "--cwd" => request.cwd = Some(PathBuf::from(value())),
                "--session" => request.session = Some(value()),
                "--control" => request.control = true,
                "--stream" => stream = true,
                "--mode" => {
                    request.mode = Some(
                        PermissionMode::parse(&value())
                            .unwrap_or_else(|e| emit_error(&format!("--mode {e}"))),
                    );
                }
                "--prompt-file" => {
                    if value() != "-" {
                        emit_error("the engine mode reads the prompt from stdin only");
                    }
                    let mut prompt = String::new();
                    if std::io::stdin().read_to_string(&mut prompt).is_err() {
                        emit_error("could not read prompt from stdin");
                    }
                    request.prompt.push(prompt);
                }
                other => emit_error(&format!(
                    "unrecognized flag `{other}` (the fake mirrors `oneharness run`)"
                )),
            }
            i += 1;
        }
        request.stream = Some(stream);
        let mut sink = Stream;
        let outcome = run_engine(
            &request,
            RunControls {
                events: if stream { Some(&mut sink) } else { None },
                cancel: CancelToken::new(),
                signal_cancel: false,
                version: None,
            },
        )
        .unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(2);
        });
        if stream {
            publish(RunStreamEnvelope::Result {
                report: outcome.report,
            });
        } else {
            let report = serde_json::to_string(&outcome.report)
                .unwrap_or_else(|e| emit_error(&format!("could not serialize the report: {e}")));
            println!("{report}");
        }
        std::process::exit(outcome.exit_code);
    }

    struct Stream;

    impl EventSink for Stream {
        fn run_began(&mut self, begun: &RunBegun) -> SinkStep {
            publish(RunStreamEnvelope::RunStarted(begun.clone()));
            SinkStep::Continue
        }

        fn event(&mut self, _harness_id: &str, event: &ActionEvent) -> SinkStep {
            publish(RunStreamEnvelope::Event {
                event: event.clone(),
            });
            SinkStep::Continue
        }
    }

    fn publish(envelope: RunStreamEnvelope) {
        let value = serde_json::to_value(envelope)
            .unwrap_or_else(|e| emit_error(&format!("could not serialize the stream: {e}")));
        super::write_line(&value);
    }

    /// `oneharness config`: the layered configuration with every value's source,
    /// for the same `--config` list `run` was given and the same working directory.
    fn explain(args: &[String]) -> ! {
        let mut explicit = Vec::new();
        let mut cwd = std::env::current_dir()
            .unwrap_or_else(|e| emit_error(&format!("could not read the working directory: {e}")));
        let mut i = 0;
        while i < args.len() {
            let next = args
                .get(i + 1)
                .filter(|value| !value.starts_with("--"))
                .cloned();
            match (args[i].as_str(), next) {
                ("--config", Some(path)) => explicit.push(PathBuf::from(path)),
                ("--cwd", Some(dir)) => cwd = PathBuf::from(dir),
                (flag @ ("--config" | "--cwd"), None) => {
                    emit_error(&format!("{flag} needs a value"))
                }
                (other, _) => emit_error(&format!("`config` does not take `{other}` here")),
            }
            i += 2;
        }
        let layers = oneharness_core::io::config::load_layers(&explicit, false, Path::new(&cwd))
            .unwrap_or_else(|e| emit_error(&e.to_string()));
        let report = oneharness_core::domain::config::explain(&layers);
        let report = serde_json::to_string(&report)
            .unwrap_or_else(|e| emit_error(&format!("could not serialize the config report: {e}")));
        println!("{report}");
        std::process::exit(0);
    }
}
