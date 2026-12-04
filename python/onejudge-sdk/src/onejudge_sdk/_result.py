"""Convenient typed view over a validated onejudge report."""

from __future__ import annotations

from collections.abc import Sequence
from dataclasses import dataclass
from typing import Optional

from ._generated_types import (
    ControlAddress,
    NamedVerdict,
    RunReport,
    SideCompaction,
    SpawnedProcess,
    Telemetry,
    Usage,
)


@dataclass(frozen=True)
class RunResult:
    """A completed or incomplete run, retaining process and raw report data."""

    exit_code: int
    stderr: str
    raw: RunReport

    @property
    def completed(self) -> bool:
        """Whether onejudge exited with its completed/evals-passed status."""
        return self.exit_code == 0

    @property
    def verdicts(self) -> Sequence[NamedVerdict]:
        """Return the report's ordered verdicts."""
        return self.raw.get("verdicts", [])

    @property
    def usage(self) -> Usage:
        """Return aggregate usage, or an empty mapping when unavailable."""
        return self.raw.get("usage") or {}

    @property
    def telemetry(self) -> Optional[Telemetry]:
        """Return two-party timing/usage and native linkage when available."""
        return self.raw.get("telemetry")

    @property
    def processes(self) -> Sequence[SpawnedProcess]:
        """Return the processes the run spawned, with any embedder-owned group."""
        return self.raw.get("processes", [])

    @property
    def control(self) -> Optional[ControlAddress]:
        """Return where `oneharness interrupt` addresses this run's turn.

        ``None`` when turn control was not asked for, and also when it was asked
        for and refused -- ``control_unavailable`` is what tells those apart.
        """
        return self.raw.get("control")

    @property
    def control_unavailable(self) -> Optional[str]:
        """Return why an *asked-for* control channel is missing, if one is."""
        return self.raw.get("control_unavailable")

    @property
    def assistant_turns(self) -> int:
        """Count assistant turns in the transcript."""
        messages = self.raw["transcript"]["messages"]
        return sum(message["role"] == "assistant" for message in messages)

    @property
    def agent_turns(self) -> int:
        """Alias assistant turns using ai-orchestrator terminology."""
        return self.assistant_turns


@dataclass(frozen=True)
class CompactResult:
    """What ``onejudge compact`` did to each side of an idle conversation.

    ``outcomes`` holds one validated outcome per configured side, in the order
    onejudge reports them: the agent side, then each supervisor side in panel
    list order.
    """

    exit_code: int
    stderr: str
    outcomes: Sequence[SideCompaction]

    @property
    def succeeded(self) -> bool:
        """Whether no side ended ``failed``, ``unread`` or ``cancelled`` (exit 0)."""
        return self.exit_code == 0
