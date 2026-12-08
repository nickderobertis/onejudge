"""Public Python SDK tests across real subprocess boundaries."""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import sys
import tempfile
import time
import unittest
from collections.abc import Mapping
from pathlib import Path

from onejudge_sdk import (
    ContractError,
    EventHandler,
    JudgeTool,
    OneJudge,
    OneJudgeProcessError,
    OneJudgeTimeoutError,
    RunConfig,
    StreamEvent,
)


class _HandlerFailure(Exception):
    """Raised by an `on_event` handler, to prove it reaches the caller intact."""


ROOT = Path(__file__).resolve().parents[3]
SUFFIX = ".exe" if os.name == "nt" else ""
BINARY = ROOT / "target" / "debug" / f"onejudge{SUFFIX}"
ECHO = ROOT / "target" / "debug" / f"onejudge-echo-provider{SUFFIX}"
FIXTURE = Path(__file__).with_name("fixture_cli.py")
FAKE_HARNESS = ROOT / "target" / "debug" / f"onejudge-fake-harness{SUFFIX}"
ONEHARNESS_CLI = ROOT / "target" / "debug" / f"onejudge-oneharness-cli{SUFFIX}"


def rust_schema_version() -> int:
    """The `SCHEMA_VERSION` the crate under test stamps, read off its source.

    Read rather than copied: the copy this replaced said 10 while the crate stamped
    11, so the real-binary journeys below asserted a version no build could write.
    """
    source = (ROOT / "crates" / "onejudge" / "src" / "report.rs").read_text(encoding="utf-8")
    for line in source.splitlines():
        if line.startswith("pub const SCHEMA_VERSION: u32 = "):
            return int(line.split("=")[1].strip().rstrip(";"))
    raise AssertionError("report.rs declares SCHEMA_VERSION")


def command_config(*, incomplete: bool = False) -> RunConfig:
    """Build a config that drives the real command-provider boundary."""
    config: RunConfig = {
        "provider": {"kind": "command", "command": [str(ECHO)]},
        "system_prompt": "work carefully [[event:git status]]",
        "evals": [{"criterion": "git status", "kind": "boolean"}],
    }
    if incomplete:
        config["user"] = {"persona": "tester", "max_turns": 1}
    return config


class _IdleConversation:
    """A two-party conversation run to completion, then left idle to compact.

    Both parties run through the released oneharness CLI shell; only the paid
    harness is doubled (`onejudge-fake-harness`, which files every conversation at
    a context of 1000 tokens), exactly as `onejudge-cli-e2e`'s `compact.rs` drives
    the verb from the command line.
    """

    SIZE = 1000

    def __init__(self, session: str, threshold: int) -> None:
        self.root = Path(tempfile.mkdtemp(prefix="oj-sdk-compact-"))
        worktree = self.root / "worktree"
        worktree.mkdir()
        (worktree / "SKILL.md").write_text("---\nname: demo\n---\nDo it.\n", encoding="utf-8")
        for who in ("worker", "judge"):
            (self.root / f"{who}.toml").write_text(
                f'harnesses = ["claude-code:{who}"]\n'
                f"history_dir = {json.dumps(str(self.root / 'history'))}\n\n"
                f"[harness.claude-code]\nbin = {json.dumps(str(FAKE_HARNESS))}\n"
                f"[harness.claude-code.variant.{who}.env]\n"
                f'ONEJUDGE_FAKE_HARNESS_WHO = "{who}"\n',
                encoding="utf-8",
            )
        evaluated = self.root / "evaluated.log"
        self.config: RunConfig = {
            "provider": {
                "kind": "oneharness",
                "bin": str(ONEHARNESS_CLI),
                "worker_config": str(self.root / "worker.toml"),
                "judge_config": str(self.root / "judge.toml"),
            },
            "skill": str(worktree),
            "system_prompt": "[[reply:on it]]",
            "session": session,
            "idle_compact": {
                "agent_above_tokens": threshold,
                "supervisor_above_tokens": threshold,
            },
            "user": {
                "persona": (
                    f"A reviewer. [[artifact-evaluator:{evaluated}]][[artifact-supervisor-turns:2]]"
                ),
                "done_when": "the job is done",
                "max_turns": 3,
                "settle_on_noop": False,
            },
        }
        self.env = {
            "XDG_STATE_HOME": str(self.root / "state"),
            "XDG_CONFIG_HOME": str(self.root / "config-home"),
            "CLAUDE_CONFIG_DIR": str(self.root / "claude"),
            "ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS": "1",
            "ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG": str(self.root / "conversations.jsonl"),
        }

    def environment(self, extra: Mapping[str, str]) -> dict[str, str]:
        return {**self.env, **extra}

    def compactions(self) -> int:
        """How many compactions the harness double has been asked for."""
        log = self.root / "conversations.jsonl"
        if not log.exists():
            return 0
        lines = log.read_text(encoding="utf-8").splitlines()
        return sum(json.loads(line)["side"] == "compact" for line in lines if line)


class OneJudgeTests(unittest.IsolatedAsyncioTestCase):
    """Exercise the public client through subprocesses."""

    async def test_real_cli_completed_and_incomplete_results(self) -> None:
        """Preserve both normal onejudge result exit codes and report fields."""
        directory = tempfile.mkdtemp(prefix="onejudge-sdk-cwd-")
        client = OneJudge(executable=str(BINARY), env={"ONEHARNESS_TIMEOUT": "41"})
        complete = await client.run(
            command_config(),
            "python sdk boundary",
            cwd=directory,
            env={"ONEHARNESS_HISTORY_LABELS": "graph=python"},
            provider="command",
            timeout=30,
        )
        self.assertEqual(complete.exit_code, 0)
        self.assertTrue(complete.completed)
        self.assertEqual(complete.assistant_turns, 1)
        self.assertEqual(complete.agent_turns, 1)
        self.assertEqual(complete.verdicts[0]["verdict"]["value"], True)
        input_tokens = complete.usage["input_tokens"]
        self.assertIsNotNone(input_tokens)
        self.assertGreater(input_tokens or 0, 0)
        self.assertEqual(complete.raw["schema_version"], rust_schema_version())
        # A run that never asked for turn control reports neither an address nor
        # a reason — the two states `control` alone would collapse.
        self.assertIsNone(complete.control)
        self.assertIsNone(complete.control_unavailable)
        # The processes a run spawned are machine-readable from the CLI. No spawn
        # hook can be installed across a subprocess boundary, so none claims a group.
        self.assertTrue(complete.processes)
        self.assertTrue(all(p["pid"] > 0 for p in complete.processes))
        self.assertTrue(all(p.get("group") is None for p in complete.processes))
        self.assertIsNone(complete.telemetry)

        incomplete = await client.run(command_config(incomplete=True), "keep working")
        self.assertEqual(incomplete.exit_code, 1)
        self.assertFalse(incomplete.completed)
        self.assertEqual(incomplete.assistant_turns, 1)

    async def test_oneharness_run_exposes_typed_two_party_telemetry(self) -> None:
        """Carry timing, strict usage, and native linkage through the real CLI."""
        fake = ROOT / "target" / "debug" / f"onejudge-fake-oneharness{SUFFIX}"
        config: RunConfig = {
            "provider": {"kind": "oneharness", "bin": str(fake)},
            "system_prompt": "[[reply:telemetry ready]]",
            "evals": [{"criterion": "telemetry ready", "kind": "boolean"}],
        }
        result = await OneJudge(executable=str(BINARY)).run(config, "measure this")
        telemetry = result.telemetry
        self.assertIsNotNone(telemetry)
        assert telemetry is not None
        self.assertEqual(telemetry["agent"]["model_ms"], 10)
        self.assertEqual(telemetry["agent"]["tool_ms"], 3)
        self.assertEqual(telemetry["agent"]["time_to_first_token_ms"], 2)
        agent_usage = telemetry["agent"]["usage"]
        judge_usage = telemetry["judge"]["usage"]
        assert agent_usage is not None and judge_usage is not None
        self.assertEqual(agent_usage["cache_read_tokens"], 7)
        self.assertEqual(telemetry["judge"]["model_ms"], 5)
        self.assertEqual(telemetry["judge"]["tool_ms"], 1)
        self.assertEqual(judge_usage["output_tokens"], 1)
        self.assertEqual(telemetry["agent"]["session_ids"], ["native-onejudge-skill"])
        self.assertEqual(telemetry["judge"]["session_ids"], ["native-judge"])
        self.assertEqual([link["role"] for link in telemetry["sessions"]], ["agent", "judge"])
        self.assertTrue(all(link.get("history_id") for link in telemetry["sessions"]))

    @unittest.skipIf(sys.platform == "win32", "the control socket is a unix socket")
    async def test_a_controlled_run_publishes_the_turns_interrupt_address(self) -> None:
        """Expose where an `oneharness interrupt` process addresses the turn."""
        fake = ROOT / "target" / "debug" / f"onejudge-fake-oneharness{SUFFIX}"
        # A short store path: a unix socket address is capped near 100 bytes.
        store = tempfile.mkdtemp(prefix="oj-sdk-ctl-")
        config: RunConfig = {
            "provider": {"kind": "oneharness", "bin": str(fake), "control": True},
            "system_prompt": f"[[reply:on it]][[control-store:{store}]]",
            "session": "Run 9",
        }
        result = await OneJudge(executable=str(BINARY)).run(config, "start the long job")
        address = result.control
        self.assertIsNotNone(address)
        assert address is not None
        # Exactly the three values `oneharness interrupt` takes, and the session is
        # the handle oneharness stored (sanitized), not the one that was asked for.
        self.assertEqual(sorted(address), ["cwd", "session", "session_dir"])
        self.assertEqual(address["session"], "run-9-skill")
        self.assertEqual(Path(address["session_dir"]), Path(store).resolve())
        self.assertIsNone(result.control_unavailable)
        shutil.rmtree(store, ignore_errors=True)

    async def test_a_failed_run_is_attributed_to_the_harness_identities_it_tried(self) -> None:
        """Carry onejudge's structured failure document, not just its stderr."""
        fake = ROOT / "target" / "debug" / f"onejudge-fake-oneharness{SUFFIX}"
        config: RunConfig = {
            "provider": {"kind": "oneharness", "bin": str(fake)},
            "system_prompt": "[[fallback-exhausted:codex|quota,claude-code|auth]]",
        }
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).run(config, "fail this")
        failure = raised.exception.failure
        self.assertIsNotNone(failure)
        assert failure is not None
        self.assertEqual(failure["error"]["kind"], "auth")
        telemetry = failure["telemetry"]
        assert telemetry is not None
        attribution = telemetry["attribution"][0]
        self.assertEqual(attribution["role"], "agent")
        self.assertIsNone(attribution.get("ran"))
        self.assertEqual(
            [candidate["harness_id"] for candidate in attribution["candidates"]],
            ["codex", "claude-code"],
        )
        self.assertEqual(
            [fell["reason"] for fell in attribution["fell_through"]],
            ["quota", "auth"],
        )

    async def test_a_streamed_failure_carries_its_document_from_stderr(self) -> None:
        """A streamed run keeps stdout for the protocol and the document on stderr."""
        fake = ROOT / "target" / "debug" / f"onejudge-fake-oneharness{SUFFIX}"
        config: RunConfig = {
            "provider": {"kind": "oneharness", "bin": str(fake), "stream": True},
            "system_prompt": "[[fallback-exhausted:codex|quota]]",
        }
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).run(
                config, "fail this", on_event=lambda _event: None
            )
        failure = raised.exception.failure
        assert failure is not None
        self.assertEqual(failure["error"]["kind"], "quota")
        telemetry = failure["telemetry"]
        assert telemetry is not None
        self.assertEqual(len(telemetry["attribution"][0]["candidates"]), 1)

    async def test_an_unspawnable_provider_is_classified_without_any_attribution(self) -> None:
        """A provider that never started names no identity, and says so."""
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).run(
                {"provider": {"kind": "oneharness", "bin": "definitely-not-a-binary-xyz"}},
                "go",
            )
        failure = raised.exception.failure
        assert failure is not None
        self.assertEqual(failure["error"]["kind"], "spawn")
        self.assertIsNone(failure.get("telemetry"))

    async def test_a_config_refusal_before_any_run_leaves_no_document(self) -> None:
        """onejudge refuses a bad config before driving anything, so there is none."""
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).run(
                {"skill": "/definitely/not/a/skill/directory"}, "go"
            )
        self.assertIsNone(raised.exception.failure)
        self.assertIn("config error", raised.exception.stderr)

    async def test_required_skills_pass_the_generated_contract_and_reach_the_cli(self) -> None:
        """The SDK accepts `required_skills` and hands it over; the CLI rules on it."""
        config = command_config()
        config["required_skills"] = ["run-e2e"]
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).run(config, "go")
        # A `command` worker cannot deliver a skill, so onejudge itself refuses the
        # key it was handed: the SDK neither dropped it nor refused it first.
        self.assertEqual(raised.exception.returncode, 2)
        self.assertIn("`required_skills`", raised.exception.stderr)
        with self.assertRaises(ContractError):
            # A deliberately invalid value: skills are a list of names.
            await OneJudge(executable="definitely-not-started").run(
                {"required_skills": "run-e2e"},
                "go",
            )

    async def test_version_four_report_without_telemetry_remains_compatible(self) -> None:
        """An upgraded SDK accepts and exposes no telemetry for a v4 report."""
        client = OneJudge(
            executable=sys.executable,
            executable_args=(str(FIXTURE),),
            env={"ONEJUDGE_SDK_FIXTURE_MODE": "v4-report"},
        )
        result = await client.run({}, "legacy")
        self.assertEqual(result.raw["schema_version"], 4)
        self.assertIsNone(result.telemetry)

    async def test_streamed_run_observes_events_as_they_arrive(self) -> None:
        """Deliver each tool event during the run, then the same final result."""
        fake = ROOT / "target" / "debug" / f"onejudge-fake-oneharness{SUFFIX}"
        release = Path(tempfile.mkdtemp(prefix="onejudge-sdk-stream-")) / "release.marker"
        config: RunConfig = {
            "provider": {"kind": "oneharness", "bin": str(fake), "stream": True},
            "system_prompt": (
                f"[[reply:streamed]][[event:git commit -m fix]][[stream-wait:{release}]]"
            ),
            "evals": [{"criterion": "git commit", "kind": "boolean"}],
        }
        seen: list[StreamEvent] = []

        def watch(event: StreamEvent) -> None:
            # The fake harness blocks until this file exists, so the run can only
            # finish if this handler really ran mid-turn.
            seen.append(event)
            release.write_text("go", encoding="utf-8")

        result = await OneJudge(executable=str(BINARY)).run(
            config, "please commit", on_event=watch, timeout=60
        )
        self.assertEqual(len(seen), 1)
        self.assertEqual(seen[0]["turn"], 1)
        self.assertEqual(seen[0]["event"]["name"], "bash")
        self.assertEqual(seen[0]["event"]["input"], {"command": "git commit -m fix"})
        # The terminal line carries the ordinary, validated result.
        self.assertEqual(result.exit_code, 0)
        self.assertTrue(result.completed)
        self.assertEqual(result.raw["schema_version"], rust_schema_version())
        self.assertEqual(result.assistant_turns, 1)
        self.assertEqual(result.verdicts[0]["verdict"]["value"], True)

    async def test_streamed_run_over_a_buffered_provider_still_yields_the_report(self) -> None:
        """Watch a provider that does not stream: events replay, result is intact."""
        seen: list[StreamEvent] = []
        result = await OneJudge(executable=str(BINARY)).run(
            command_config(), "python stream boundary", on_event=seen.append
        )
        self.assertEqual([event["event"]["input"] for event in seen], [{"command": "git status"}])
        self.assertTrue(result.completed)

    async def test_judge_tool_lines_reach_their_own_handler_and_are_validated(self) -> None:
        """A judge's tool events are delivered apart from the worker's, typed."""
        client = OneJudge(
            executable=sys.executable,
            executable_args=(str(FIXTURE),),
            env={"ONEJUDGE_SDK_FIXTURE_MODE": "judge-tool-stream"},
        )
        events: list[StreamEvent] = []
        tools: list[JudgeTool] = []
        result = await client.run(
            {}, "fixture task", on_event=events.append, on_judge_tool=tools.append
        )
        self.assertEqual(len(events), 1)
        self.assertEqual(
            [(t["turn"], t["judge"], t["event"]["name"]) for t in tools], [(1, "reviewer", "Bash")]
        )
        self.assertEqual(result.exit_code, 0)
        # Either handler alone streams the run; the other kind of line is still
        # read and validated, just not handed to anyone.
        only_judge: list[JudgeTool] = []
        await client.run({}, "fixture task", on_judge_tool=only_judge.append)
        self.assertEqual(len(only_judge), 1)
        await client.run({}, "fixture task", on_event=lambda _event: None)
        bad = OneJudge(
            executable=sys.executable,
            executable_args=(str(FIXTURE),),
            env={"ONEJUDGE_SDK_FIXTURE_MODE": "bad-judge-tool"},
        )
        with self.assertRaises(ContractError) as raised:
            await bad.run({}, "fixture task", on_event=lambda _event: None)
        self.assertIn("invalid onejudge judge tool event", str(raised.exception))
        with self.assertRaises(ContractError):
            # Deliberately invalid: exercises the boundary check.
            await client.run({}, "task", on_judge_tool="nope")  # type: ignore[arg-type]

    async def test_malformed_stream_lines_are_typed_contract_errors(self) -> None:
        """Reject an unmodelled envelope and a stream with no terminal line."""
        for mode, needle in (
            ("garbage-stream", "stream line was not valid JSON"),
            ("scalar-stream", "stream line was not a JSON object"),
            ("bad-stream", "unrecognized onejudge stream line type"),
            ("truncated-stream", "without a terminal result line"),
            # `event* result EOF`: nothing may follow the terminal line.
            ("trailing-unknown", "after its terminal result line"),
            ("trailing-event", "after its terminal result line"),
            ("trailing-result", "after its terminal result line"),
        ):
            client = OneJudge(
                executable=sys.executable,
                executable_args=(str(FIXTURE),),
                env={"ONEJUDGE_SDK_FIXTURE_MODE": mode},
            )
            with self.subTest(mode=mode), self.assertRaises(ContractError) as raised:
                await client.run({}, "fixture task", on_event=lambda _event: None)
            self.assertIn(needle, str(raised.exception))

    async def test_streaming_failure_fails_fast_and_reaps_the_child(self) -> None:
        """End the call on the failure, not on a child that keeps running."""

        def explode(_event: StreamEvent) -> None:
            raise _HandlerFailure("handler gave up")

        def ignore(_event: StreamEvent) -> None:
            return None

        directory = Path(tempfile.mkdtemp(prefix="onejudge-sdk-reap-"))
        cases: tuple[tuple[str, type[Exception], EventHandler], ...] = (
            # A forbidden trailing line from a process that then blocks.
            ("trailing-then-block", ContractError, ignore),
            # A well-formed event whose handler raises, same blocking process.
            ("blocking-stream", _HandlerFailure, explode),
        )
        for mode, expected, handler in cases:
            pid_path = directory / f"{mode}.pid"
            client = OneJudge(
                executable=sys.executable,
                executable_args=(str(FIXTURE),),
                env={
                    "ONEJUDGE_SDK_FIXTURE_MODE": mode,
                    "ONEJUDGE_SDK_FIXTURE_PID": str(pid_path),
                },
            )
            started = time.monotonic()
            with self.subTest(mode=mode), self.assertRaises(expected):
                await client.run({}, "fixture task", on_event=handler)
            # The fixture sleeps 30s after publishing; waiting it out would mean the
            # SDK hung on the child's pipes instead of failing on what it read.
            self.assertLess(time.monotonic() - started, 10, mode)
            # The stderr drain is awaited, not merely cancelled, so the failed call
            # leaves nothing of its own still scheduled.
            current = asyncio.current_task()
            self.assertEqual(
                [task for task in asyncio.all_tasks() if task is not current], [], mode
            )
            pid = int(pid_path.read_text(encoding="utf-8"))
            if os.name != "nt":  # POSIX-only liveness probe
                with self.subTest(mode=mode), self.assertRaises(ProcessLookupError):
                    os.kill(pid, 0)

    @unittest.skipIf(sys.platform == "win32", "the harness double files conversations on unix")
    async def test_compact_reports_each_side_of_an_idle_conversation(self) -> None:
        """Exit 1 and exit 0 are both typed results carrying every side's outcome."""
        conversation = _IdleConversation("sdk-compact", _IdleConversation.SIZE // 2)
        client = OneJudge(executable=str(BINARY))
        ran = await client.run(
            conversation.config,
            "start the job [[evaluate]] and report when the job is done",
            cwd=str(conversation.root),
            env=conversation.env,
            timeout=120,
        )
        self.assertTrue(ran.completed, ran.stderr)

        # A compaction the harness refuses: exit 1, each side `failed` with its
        # reason, and nothing compacted.
        refused = await client.compact(
            conversation.config,
            cwd=str(conversation.root),
            env=conversation.environment({"ONEJUDGE_FAKE_HARNESS_COMPACT": "fail"}),
            timeout=120,
        )
        self.assertEqual(refused.exit_code, 1)
        self.assertFalse(refused.succeeded)
        self.assertEqual([o["side"] for o in refused.outcomes], ["agent", "supervisor"])
        for outcome in refused.outcomes:
            self.assertEqual(outcome["status"], "failed", outcome)
            self.assertTrue(outcome["reason"], outcome)

        # The same idle conversation, compacted: exit 0, sides in order, and the
        # harness asked once more per side (it logs refused attempts too).
        attempts = conversation.compactions()
        compacted = await client.compact(
            conversation.config,
            provider="oneharness",
            cwd=str(conversation.root),
            env=conversation.env,
            timeout=120,
        )
        self.assertEqual(compacted.exit_code, 0, compacted.stderr)
        self.assertTrue(compacted.succeeded)
        self.assertIsInstance(compacted.stderr, str)
        self.assertEqual(
            [(o["side"], o["session"], o["status"]) for o in compacted.outcomes],
            [
                ("agent", "sdk-compact-skill", "compacted"),
                ("supervisor", "sdk-compact-user", "compacted"),
            ],
        )
        for outcome in compacted.outcomes:
            self.assertEqual(outcome["threshold"], _IdleConversation.SIZE // 2)
            self.assertEqual(outcome["context_tokens"], _IdleConversation.SIZE)
            self.assertIsNone(outcome["reason"])
        self.assertEqual(conversation.compactions(), attempts + 2)
        shutil.rmtree(conversation.root, ignore_errors=True)

    async def test_compact_config_or_usage_failure_raises_process_error(self) -> None:
        """A refused config or command line is a process error, never a result."""
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).compact(
                {"skill": "/definitely/not/a/skill/directory"}
            )
        self.assertEqual(raised.exception.returncode, 2)
        self.assertIn("config error", raised.exception.stderr)

        usage = OneJudge(executable=str(BINARY), executable_args=("--not-a-flag",))
        with self.assertRaises(OneJudgeProcessError) as raised:
            await usage.compact({})
        self.assertEqual(raised.exception.returncode, 2)
        self.assertIn("--not-a-flag", raised.exception.stderr)

        client = OneJudge(executable="definitely-not-started")
        for config, kwargs in (
            ({"unknown": True}, {}),
            ({}, {"provider": "other"}),
            ({}, {"timeout": 0}),
            ({}, {"env": {"BAD=NAME": "value"}}),
        ):
            with self.subTest(config=config, kwargs=kwargs), self.assertRaises(ContractError):
                # Deliberately invalid: refused before anything is spawned.
                await client.compact(config, **kwargs)  # type: ignore[arg-type]

    async def test_compact_rejects_outcomes_outside_the_generated_contract(self) -> None:
        """Parsed JSON that violates the side-compaction schema is a ContractError."""
        for mode, needle in (
            ("compaction-bad-status", "invalid onejudge compaction contract at [1]"),
            ("compaction-missing-field", "invalid onejudge compaction contract at [0]"),
            ("compaction-object", "expected a JSON array"),
            ("compaction-garbage", "compact returned invalid JSON"),
        ):
            client = OneJudge(
                executable=sys.executable,
                executable_args=(str(FIXTURE),),
                env={"ONEJUDGE_SDK_FIXTURE_MODE": mode},
            )
            with self.subTest(mode=mode), self.assertRaises(ContractError) as raised:
                await client.compact({})
            self.assertIn(needle, str(raised.exception))
        # The well-formed outcome the bad ones are edits of is a typed result.
        good = OneJudge(
            executable=sys.executable,
            executable_args=(str(FIXTURE),),
            env={"ONEJUDGE_SDK_FIXTURE_MODE": "compaction-valid"},
        )
        result = await good.compact({})
        self.assertEqual(result.exit_code, 1)
        self.assertEqual([o["status"] for o in result.outcomes], ["unread", "skipped"])

    async def test_on_event_is_validated_before_spawn(self) -> None:
        """A non-callable handler fails at the Python boundary, not mid-run."""
        client = OneJudge(executable="definitely-not-started")
        with self.assertRaises(ContractError):
            # Deliberately invalid: exercises the boundary check.
            await client.run({}, "task", on_event="not callable")  # type: ignore[arg-type]

    async def test_real_cli_runtime_error_keeps_exit_and_stderr(self) -> None:
        """Exit 2 remains distinguishable from an incomplete report."""
        config: RunConfig = {
            "provider": {"kind": "command", "command": ["missing-onejudge-provider"]}
        }
        with self.assertRaises(OneJudgeProcessError) as raised:
            await OneJudge(executable=str(BINARY)).run(config, "fail loudly")
        self.assertEqual(raised.exception.returncode, 2)
        self.assertIn("run failed", raised.exception.stderr)

    async def test_input_contract_rejects_bad_values_before_spawn(self) -> None:
        """Validate config, task, provider, and timeout at the Python boundary."""
        client = OneJudge(executable="definitely-not-started")
        for config, task, kwargs in (
            ({"unknown": True}, "task", {}),
            ({}, 7, {}),
            ({}, "task", {"provider": "other"}),
            ({}, "task", {"timeout": 0}),
            ({}, "task", {"timeout": True}),
            ({}, "task", {"env": {"BAD=NAME": "value"}}),
            ({}, "task", {"env": {"GOOD": "bad\0value"}}),
        ):
            with self.subTest(config=config, kwargs=kwargs), self.assertRaises(ContractError):
                # These deliberately invalid inputs exercise runtime validation.
                await client.run(config, task, **kwargs)  # type: ignore[arg-type]

    async def test_invalid_json_and_timeout_are_typed(self) -> None:
        """Malformed stdout and caller cancellation fail loudly."""
        invalid = OneJudge(
            executable=sys.executable,
            executable_args=(str(FIXTURE),),
            env={"ONEJUDGE_SDK_FIXTURE_MODE": "invalid-json"},
        )
        with self.assertRaises(ContractError):
            await invalid.run({}, "fixture task")

        slow = OneJudge(
            executable=sys.executable,
            executable_args=(str(FIXTURE),),
            env={"ONEJUDGE_SDK_FIXTURE_MODE": "timeout"},
        )
        with self.assertRaises(OneJudgeTimeoutError) as raised:
            await slow.run({}, "fixture task", timeout=0.01)
        self.assertEqual(raised.exception.returncode, -1)
        self.assertEqual(raised.exception.timeout, 0.01)

    async def test_environment_and_path_executable_resolution(self) -> None:
        """Honor ONEJUDGE_BIN, then PATH when no constructor executable is set."""
        config = command_config()
        previous = os.environ.get("ONEJUDGE_BIN")
        try:
            os.environ["ONEJUDGE_BIN"] = str(BINARY)
            result = await OneJudge().run(config, "environment binary")
            self.assertTrue(result.completed)
            del os.environ["ONEJUDGE_BIN"]
            path = os.pathsep.join((str(BINARY.parent), os.environ.get("PATH", "")))
            result = await OneJudge(env={"PATH": path}).run(config, "path binary")
            self.assertTrue(result.completed)
        finally:
            if previous is None:
                os.environ.pop("ONEJUDGE_BIN", None)
            else:
                os.environ["ONEJUDGE_BIN"] = previous


if __name__ == "__main__":
    unittest.main()
