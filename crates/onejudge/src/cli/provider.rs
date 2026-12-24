//! [`AnyProvider`]: a runtime-dispatched [`Provider`] the CLI builds from a
//! validated [`ProviderSpec`]. The library's providers are static types
//! (`SplitProvider<S, J>` is generic), so the CLI — which picks a backend at
//! runtime from YAML — needs one concrete type that erases the choice.
//! `AnyProvider` is that type: it owns each backend as an enum variant and forwards
//! every [`Provider`] method, dispatching a `split` to its skill child and its
//! [`JudgePanel`] exactly as [`SplitProvider`] would.

use std::ops::ControlFlow;

use oneharness_core::domain::events::ActionEvent;

use crate::{
    Assessment, AssistantTurn, CommandProvider, EvidenceContext, JudgeAbilities, JudgeEntry,
    JudgePanel, JudgeQuery, JudgeVerdict, LlmlintProvider, Message, OneharnessProvider, Provider,
    SharedSpawnHook, SkillRef, SupervisorQuery, SupervisorTurn, ToolEvent, UserTurn,
};

use super::config::{ProviderKind, ProviderSpec};
use super::CliError;
use crate::sealed::SideSeal;

/// A [`Provider`] whose backend is chosen at runtime from a [`ProviderSpec`].
#[allow(
    clippy::large_enum_variant,
    reason = "exactly one of these exists per run (two for a `split`), and it lives for the whole \
              run — so the unused bytes of a smaller variant are a few hundred on the stack, once. \
              Boxing the oneharness backend would change a public variant's shape to buy that."
)]
pub enum AnyProvider {
    /// The default oneharness backend.
    Oneharness(OneharnessProvider),
    /// A custom JSON-lines command backend.
    Command(CommandProvider),
    /// A judge whose verdict is one `llmlint` run over the worker's tree. Only
    /// ever built as a judge of a [`AnyProvider::Split`] panel; every worker-side
    /// call on it is [`crate::Error::Invalid`].
    Llmlint(LlmlintProvider),
    /// A composed skill-runner + judge-panel backend, dispatched like
    /// [`crate::SplitProvider`].
    Split {
        /// Runs the worker's turns.
        skill: Box<AnyProvider>,
        /// The judges — one or more, run concurrently and combined — that judge
        /// and play the simulated user.
        judges: JudgePanel<AnyProvider>,
    },
    /// One side of a conversation sealed in a confidentiality domain: a backend
    /// above, run inside the conversation's live area, with every failure it
    /// returns classified. Built by the run driver for a plan that resolves to a
    /// domain, never by [`AnyProvider::build`].
    Sealed(Box<SealedSide>),
}

impl AnyProvider {
    /// Build a provider from a validated [`ProviderSpec`].
    ///
    /// # Errors
    /// [`CliError::Config`] if a backend's argv is empty or otherwise invalid.
    pub fn build(spec: &ProviderSpec) -> Result<Self, CliError> {
        match spec {
            ProviderSpec::Oneharness {
                bin,
                judge_config,
                worker_config,
                instructions,
                events,
                stream,
                control,
                mock_harness,
            } => {
                let mut provider = OneharnessProvider::new()
                    .with_streaming(*stream)
                    .with_control(*control);
                // Only when the config named one: an unset `bin` is the
                // in-process engine, and `with_bin` would opt out of it.
                if let Some(bin) = bin {
                    provider = provider.with_bin(bin);
                }
                // After `bin`, so a named binary is the one the mocked run spawns
                // (naming a mock harness only falls back to `oneharness` on PATH).
                for id in mock_harness {
                    provider = provider.with_mock_harness(id);
                }
                if let Some(config) = worker_config {
                    provider = provider.with_worker_config(config);
                }
                provider = match crate::oneharness::cli_judge_config(judge_config.as_deref()) {
                    Some(config) => provider.with_judge_config(config),
                    None => provider.with_judge_config_discovery(),
                };
                if let Some(instructions) = instructions {
                    provider = provider.with_judge_instructions(instructions.clone());
                }
                if let Some(events) = events {
                    provider = provider.with_judge_events(*events);
                }
                Ok(AnyProvider::Oneharness(provider))
            }
            ProviderSpec::Command { command } => {
                let provider = CommandProvider::new(command.clone())
                    .map_err(|e| CliError::Config(e.to_string()))?;
                Ok(AnyProvider::Command(provider))
            }
            ProviderSpec::Llmlint {
                bin,
                config,
                diff_base,
                args,
            } => {
                // The probe runs here, so an absent `llmlint` is a config error
                // before any turn — never a judge that silently passes.
                let mut provider =
                    LlmlintProvider::new(bin).map_err(|e| CliError::Config(e.to_string()))?;
                if let Some(config) = config {
                    provider = provider.with_config(config.clone());
                }
                if let Some(base) = diff_base {
                    provider = provider.with_diff_base(base.clone());
                }
                Ok(AnyProvider::Llmlint(provider.with_args(args.clone())))
            }
            ProviderSpec::Split { skill, judges, .. } => Ok(AnyProvider::Split {
                skill: Box::new(AnyProvider::build(skill)?),
                judges: JudgePanel::new(
                    judges
                        .iter()
                        .map(|judge| {
                            Ok(JudgeEntry::new(
                                judge.label.clone(),
                                judge.provider.kind().as_str(),
                                AnyProvider::build(&judge.provider)?,
                            )
                            .with_abilities(abilities_of(judge.provider.kind())))
                        })
                        .collect::<Result<Vec<_>, CliError>>()?,
                )
                .map_err(|e| CliError::Config(e.to_string()))?,
            }),
        }
    }

    /// Seal every side this backend holds in `seal`'s conversation: the worker
    /// side as `worker`, each judge as `judge[<label>]`.
    pub(crate) fn sealed(self, seal: &SideSeal) -> Self {
        match self {
            AnyProvider::Split { skill, judges } => AnyProvider::Split {
                skill: Box::new(skill.sealed_as(seal, "worker", "worker")),
                judges: judges.map_labelled(|label, judge| {
                    let side = format!("judge[{label}]");
                    judge.sealed_as(seal, &side, &side)
                }),
            },
            // One backend playing both parties: its judge side has no label of
            // its own, so it takes the one a judge of its kind defaults to.
            other => other.sealed_as(seal, "worker", "judge[oneharness]"),
        }
    }

    /// Seal this backend as one side, its worker-side calls under `worker` and
    /// its judge-side calls under `judge`.
    fn sealed_as(self, seal: &SideSeal, worker: &str, judge: &str) -> Self {
        let (worker, judge) = (seal.labelled(worker), seal.labelled(judge));
        let inner = match self {
            AnyProvider::Oneharness(p) => {
                AnyProvider::Oneharness(p.with_seal(worker.clone(), judge.clone()))
            }
            AnyProvider::Command(p) => AnyProvider::Command(p.with_seal(judge.clone())),
            // A nested split is sealed side by side; an `llmlint` judge never
            // reaches here, because a sealed plan holding one is refused.
            AnyProvider::Split { .. } => return self.sealed(seal),
            other @ (AnyProvider::Llmlint(_) | AnyProvider::Sealed(_)) => other,
        };
        AnyProvider::Sealed(Box::new(SealedSide {
            inner,
            worker,
            judge,
        }))
    }

    /// Install `hook` on this backend — and, for a `split`, on its skill child
    /// **and every judge of its panel**, so one embedder-owned group spans the
    /// whole tree rather than only the side that happened to spawn first.
    ///
    /// Each variant forwards to its own backend's `with_spawn_hook`, so this is the
    /// reach of the existing seam rather than a second grouping mechanism.
    #[must_use]
    pub fn with_spawn_hook(self, hook: SharedSpawnHook) -> Self {
        match self {
            AnyProvider::Sealed(side) => {
                let SealedSide {
                    inner,
                    worker,
                    judge,
                } = *side;
                AnyProvider::Sealed(Box::new(SealedSide {
                    inner: inner.with_spawn_hook(hook),
                    worker,
                    judge,
                }))
            }
            AnyProvider::Oneharness(p) => AnyProvider::Oneharness(p.with_spawn_hook(hook)),
            AnyProvider::Command(p) => AnyProvider::Command(p.with_spawn_hook(hook)),
            AnyProvider::Llmlint(p) => AnyProvider::Llmlint(p.with_spawn_hook(hook)),
            AnyProvider::Split { skill, judges } => AnyProvider::Split {
                skill: Box::new(skill.with_spawn_hook(hook.clone())),
                judges: judges.map_judges(|judge| judge.with_spawn_hook(hook.clone())),
            },
        }
    }
}

/// Which judge-side operations a judge of `kind` takes part in. An `llmlint`
/// judge decides and answers boolean judgements only — it scores no number,
/// writes no prose and plays no user — so the panel leaves it out of those
/// rather than reaching an operation it refuses. Every other kind has every
/// ability.
fn abilities_of(kind: ProviderKind) -> JudgeAbilities {
    match kind {
        ProviderKind::Llmlint => JudgeAbilities {
            numeric: false,
            prose: false,
            user: false,
        },
        ProviderKind::Oneharness | ProviderKind::Command | ProviderKind::Split => {
            JudgeAbilities::default()
        }
    }
}

impl Provider for AnyProvider {
    fn reports_skill_delivery(&self) -> bool {
        match self {
            AnyProvider::Sealed(p) => p.reports_skill_delivery(),
            AnyProvider::Oneharness(provider) => provider.reports_skill_delivery(),
            AnyProvider::Split { skill, .. } => skill.reports_skill_delivery(),
            AnyProvider::Command(_) | AnyProvider::Llmlint(_) => false,
        }
    }

    fn supervises_lost_turns(&self) -> bool {
        match self {
            AnyProvider::Sealed(p) => p.supervises_lost_turns(),
            AnyProvider::Command(provider) => provider.supervises_lost_turns(),
            AnyProvider::Split { judges, .. } => judges.supervises_lost_turns(),
            AnyProvider::Oneharness(_) | AnyProvider::Llmlint(_) => false,
        }
    }

    // Telemetry is collected by the backend that made the call, so this wrapper has
    // to forward both halves — without them the CLI's report carries no telemetry
    // at all, no matter what the backend recorded.
    fn reset_telemetry(&self) {
        match self {
            AnyProvider::Sealed(p) => p.reset_telemetry(),
            AnyProvider::Oneharness(p) => p.reset_telemetry(),
            AnyProvider::Command(p) => p.reset_telemetry(),
            AnyProvider::Llmlint(p) => p.reset_telemetry(),
            AnyProvider::Split { skill, judges } => {
                skill.reset_telemetry();
                judges.reset_telemetry();
            }
        }
    }

    fn set_history_scope(&self, scope: Option<&crate::HistoryScope>) {
        match self {
            AnyProvider::Sealed(p) => p.set_history_scope(scope),
            AnyProvider::Oneharness(p) => p.set_history_scope(scope),
            AnyProvider::Command(p) => p.set_history_scope(scope),
            AnyProvider::Llmlint(p) => p.set_history_scope(scope),
            // Both sides label their runs `session=<base>`; only the judges
            // name records after it (see `SplitProvider::set_history_scope`).
            AnyProvider::Split { skill, judges } => {
                skill.set_history_scope(scope);
                judges.set_history_scope(scope);
            }
        }
    }

    fn set_judge_label(&self, label: &str) {
        match self {
            AnyProvider::Sealed(p) => p.set_judge_label(label),
            AnyProvider::Oneharness(p) => p.set_judge_label(label),
            AnyProvider::Command(p) => p.set_judge_label(label),
            AnyProvider::Llmlint(p) => p.set_judge_label(label),
            AnyProvider::Split { judges, .. } => judges.set_judge_label(label),
        }
    }

    fn conversation_opened(&self, worktree: &str) {
        match self {
            AnyProvider::Sealed(p) => p.conversation_opened(worktree),
            AnyProvider::Oneharness(p) => p.conversation_opened(worktree),
            AnyProvider::Command(p) => p.conversation_opened(worktree),
            AnyProvider::Llmlint(p) => p.conversation_opened(worktree),
            AnyProvider::Split { judges, .. } => judges.conversation_opened(worktree),
        }
    }

    fn set_judged_file(&self, file: Option<&crate::JudgedFile>) {
        match self {
            AnyProvider::Sealed(p) => p.set_judged_file(file),
            AnyProvider::Oneharness(p) => p.set_judged_file(file),
            AnyProvider::Command(p) => p.set_judged_file(file),
            AnyProvider::Llmlint(p) => p.set_judged_file(file),
            AnyProvider::Split { judges, .. } => judges.set_judged_file(file),
        }
    }

    fn take_judge_link(&self) -> Option<crate::JudgeLink> {
        match self {
            AnyProvider::Sealed(p) => p.take_judge_link(),
            AnyProvider::Oneharness(p) => p.take_judge_link(),
            AnyProvider::Command(p) => p.take_judge_link(),
            AnyProvider::Llmlint(p) => p.take_judge_link(),
            AnyProvider::Split { judges, .. } => judges.take_judge_link(),
        }
    }

    fn take_judge_tools(&self) -> Vec<crate::JudgeTools> {
        match self {
            AnyProvider::Sealed(p) => p.take_judge_tools(),
            AnyProvider::Oneharness(p) => p.take_judge_tools(),
            AnyProvider::Command(p) => p.take_judge_tools(),
            AnyProvider::Llmlint(p) => p.take_judge_tools(),
            AnyProvider::Split { judges, .. } => judges.take_judge_tools(),
        }
    }

    fn invocation_telemetry(&self) -> Vec<crate::InvocationTelemetry> {
        match self {
            AnyProvider::Sealed(p) => p.invocation_telemetry(),
            AnyProvider::Oneharness(p) => p.invocation_telemetry(),
            AnyProvider::Command(p) => p.invocation_telemetry(),
            AnyProvider::Llmlint(p) => p.invocation_telemetry(),
            AnyProvider::Split { skill, judges } => {
                let mut records = skill.invocation_telemetry();
                records.extend(judges.invocation_telemetry());
                records
            }
        }
    }

    fn spawned_processes(&self) -> Vec<crate::SpawnedProcess> {
        match self {
            AnyProvider::Sealed(p) => p.spawned_processes(),
            AnyProvider::Oneharness(p) => p.spawned_processes(),
            AnyProvider::Command(p) => p.spawned_processes(),
            AnyProvider::Llmlint(p) => p.spawned_processes(),
            AnyProvider::Split { skill, judges } => {
                let mut records = skill.spawned_processes();
                records.extend(judges.spawned_processes());
                records
            }
        }
    }

    fn supervisor_control(&self) -> crate::ControlOutcome {
        match self {
            AnyProvider::Sealed(p) => p.supervisor_control(),
            AnyProvider::Oneharness(p) => p.supervisor_control(),
            AnyProvider::Command(p) => p.supervisor_control(),
            AnyProvider::Llmlint(p) => p.supervisor_control(),
            AnyProvider::Split { judges, .. } => judges.supervisor_control(),
        }
    }

    fn take_judge_decisions(&self) -> Vec<crate::JudgeDecision> {
        match self {
            AnyProvider::Sealed(p) => p.take_judge_decisions(),
            AnyProvider::Oneharness(p) => p.take_judge_decisions(),
            AnyProvider::Command(p) => p.take_judge_decisions(),
            AnyProvider::Llmlint(p) => p.take_judge_decisions(),
            AnyProvider::Split { judges, .. } => judges.take_judge_decisions(),
        }
    }

    fn turn_control(
        &self,
        party: crate::Party,
        session: &str,
        cwd: &str,
    ) -> Option<crate::ControlAddress> {
        match self {
            AnyProvider::Sealed(p) => p.turn_control(party, session, cwd),
            AnyProvider::Oneharness(p) => p.turn_control(party, session, cwd),
            AnyProvider::Command(p) => p.turn_control(party, session, cwd),
            AnyProvider::Llmlint(p) => p.turn_control(party, session, cwd),
            AnyProvider::Split { skill, judges } => match party {
                crate::Party::Worker => skill.turn_control(party, session, cwd),
                crate::Party::Supervisor => judges.turn_control(party, session, cwd),
            },
        }
    }

    // The skill side owns the controllable turn, exactly as
    // [`crate::SplitProvider`] decides it.
    fn control(&self) -> crate::ControlOutcome {
        match self {
            AnyProvider::Sealed(p) => p.control(),
            AnyProvider::Oneharness(p) => p.control(),
            AnyProvider::Command(p) => p.control(),
            AnyProvider::Llmlint(p) => p.control(),
            AnyProvider::Split { skill, .. } => skill.control(),
        }
    }

    fn respond(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
    ) -> crate::Result<AssistantTurn> {
        match self {
            AnyProvider::Sealed(p) => p.respond(skill, messages, session),
            AnyProvider::Oneharness(p) => p.respond(skill, messages, session),
            AnyProvider::Command(p) => p.respond(skill, messages, session),
            AnyProvider::Llmlint(p) => p.respond(skill, messages, session),
            AnyProvider::Split { skill: s, .. } => s.respond(skill, messages, session),
        }
    }

    fn respond_streaming(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(&ToolEvent) -> ControlFlow<()>,
    ) -> crate::Result<AssistantTurn> {
        match self {
            AnyProvider::Sealed(p) => p.respond_streaming(skill, messages, session, on_event),
            AnyProvider::Oneharness(p) => p.respond_streaming(skill, messages, session, on_event),
            AnyProvider::Command(p) => p.respond_streaming(skill, messages, session, on_event),
            AnyProvider::Llmlint(p) => p.respond_streaming(skill, messages, session, on_event),
            AnyProvider::Split { skill: s, .. } => {
                s.respond_streaming(skill, messages, session, on_event)
            }
        }
    }

    fn respond_observing(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(&ActionEvent) -> ControlFlow<()>,
    ) -> crate::Result<AssistantTurn> {
        match self {
            AnyProvider::Sealed(p) => p.respond_observing(skill, messages, session, on_event),
            AnyProvider::Oneharness(p) => p.respond_observing(skill, messages, session, on_event),
            AnyProvider::Command(p) => p.respond_observing(skill, messages, session, on_event),
            AnyProvider::Llmlint(p) => p.respond_observing(skill, messages, session, on_event),
            AnyProvider::Split { skill: s, .. } => {
                s.respond_observing(skill, messages, session, on_event)
            }
        }
    }

    fn respond_with_history(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(crate::HarnessEvent<'_>) -> ControlFlow<()>,
    ) -> crate::Result<AssistantTurn> {
        match self {
            AnyProvider::Sealed(p) => p.respond_with_history(skill, messages, session, on_event),
            Self::Oneharness(p) => p.respond_with_history(skill, messages, session, on_event),
            Self::Command(p) => p.respond_with_history(skill, messages, session, on_event),
            Self::Llmlint(p) => p.respond_with_history(skill, messages, session, on_event),
            Self::Split { skill: p, .. } => {
                p.respond_with_history(skill, messages, session, on_event)
            }
        }
    }

    fn supervise_observing(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
        evidence: EvidenceContext<'_>,
        on_history: &mut dyn FnMut(&oneharness_core::io::run::RunBegun) -> ControlFlow<()>,
    ) -> crate::Result<SupervisorTurn> {
        match self {
            AnyProvider::Sealed(p) => {
                p.supervise_observing(query, messages, session, evidence, on_history)
            }
            Self::Oneharness(p) => {
                p.supervise_observing(query, messages, session, evidence, on_history)
            }
            Self::Command(p) => {
                p.supervise_observing(query, messages, session, evidence, on_history)
            }
            Self::Llmlint(p) => {
                p.supervise_observing(query, messages, session, evidence, on_history)
            }
            Self::Split { judges: p, .. } => {
                p.supervise_observing(query, messages, session, evidence, on_history)
            }
        }
    }

    fn simulate_user(
        &self,
        persona: &str,
        messages: &[Message],
        session: Option<&str>,
    ) -> crate::Result<UserTurn> {
        match self {
            AnyProvider::Sealed(p) => p.simulate_user(persona, messages, session),
            AnyProvider::Oneharness(p) => p.simulate_user(persona, messages, session),
            AnyProvider::Command(p) => p.simulate_user(persona, messages, session),
            AnyProvider::Llmlint(p) => p.simulate_user(persona, messages, session),
            AnyProvider::Split { judges, .. } => judges.simulate_user(persona, messages, session),
        }
    }
    fn supervise(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
    ) -> crate::Result<SupervisorTurn> {
        match self {
            AnyProvider::Sealed(p) => p.supervise(query, messages, session),
            AnyProvider::Oneharness(p) => p.supervise(query, messages, session),
            AnyProvider::Command(p) => p.supervise(query, messages, session),
            AnyProvider::Llmlint(p) => p.supervise(query, messages, session),
            AnyProvider::Split { judges, .. } => judges.supervise(query, messages, session),
        }
    }
    fn supervise_with_evidence(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
        evidence: EvidenceContext<'_>,
    ) -> crate::Result<SupervisorTurn> {
        match self {
            AnyProvider::Sealed(p) => p.supervise_with_evidence(query, messages, session, evidence),
            AnyProvider::Oneharness(p) => {
                p.supervise_with_evidence(query, messages, session, evidence)
            }
            AnyProvider::Command(p) => {
                p.supervise_with_evidence(query, messages, session, evidence)
            }
            AnyProvider::Llmlint(p) => {
                p.supervise_with_evidence(query, messages, session, evidence)
            }
            AnyProvider::Split { judges, .. } => {
                judges.supervise_with_evidence(query, messages, session, evidence)
            }
        }
    }

    fn judge(&self, query: &JudgeQuery<'_>, messages: &[Message]) -> crate::Result<JudgeVerdict> {
        match self {
            AnyProvider::Sealed(p) => p.judge(query, messages),
            AnyProvider::Oneharness(p) => p.judge(query, messages),
            AnyProvider::Command(p) => p.judge(query, messages),
            AnyProvider::Llmlint(p) => p.judge(query, messages),
            AnyProvider::Split { judges, .. } => judges.judge(query, messages),
        }
    }
    fn judge_with_evidence(
        &self,
        query: &JudgeQuery<'_>,
        messages: &[Message],
        evidence: EvidenceContext<'_>,
    ) -> crate::Result<JudgeVerdict> {
        match self {
            AnyProvider::Sealed(p) => p.judge_with_evidence(query, messages, evidence),
            AnyProvider::Oneharness(p) => p.judge_with_evidence(query, messages, evidence),
            AnyProvider::Command(p) => p.judge_with_evidence(query, messages, evidence),
            AnyProvider::Llmlint(p) => p.judge_with_evidence(query, messages, evidence),
            AnyProvider::Split { judges, .. } => {
                judges.judge_with_evidence(query, messages, evidence)
            }
        }
    }

    fn assess(&self, prompt: &str, messages: &[Message]) -> crate::Result<Assessment> {
        match self {
            AnyProvider::Sealed(p) => p.assess(prompt, messages),
            AnyProvider::Oneharness(p) => p.assess(prompt, messages),
            AnyProvider::Command(p) => p.assess(prompt, messages),
            AnyProvider::Llmlint(p) => p.assess(prompt, messages),
            AnyProvider::Split { judges, .. } => judges.assess(prompt, messages),
        }
    }
    fn assess_with_evidence(
        &self,
        prompt: &str,
        messages: &[Message],
        evidence: EvidenceContext<'_>,
    ) -> crate::Result<Assessment> {
        match self {
            AnyProvider::Sealed(p) => p.assess_with_evidence(prompt, messages, evidence),
            AnyProvider::Oneharness(p) => p.assess_with_evidence(prompt, messages, evidence),
            AnyProvider::Command(p) => p.assess_with_evidence(prompt, messages, evidence),
            AnyProvider::Llmlint(p) => p.assess_with_evidence(prompt, messages, evidence),
            AnyProvider::Split { judges, .. } => {
                judges.assess_with_evidence(prompt, messages, evidence)
            }
        }
    }
}

/// One side of a sealed conversation: the backend that plays it, and the seal
/// its failures are classified under.
///
/// Every call that can fail runs under the side's seal: the failure's words —
/// a child's stderr, an answer that did not parse, oneharness's own diagnosis —
/// are kept in the domain, and what the engine above is handed is the side's
/// label, the error kind and the child's exit. The backend beneath still reads
/// its own errors in full, so a recovery keyed on one (a refused `--session`)
/// works exactly as it does unsealed.
pub struct SealedSide {
    inner: AnyProvider,
    worker: SideSeal,
    judge: SideSeal,
}

impl SealedSide {
    /// The seal the party that makes `op` runs under.
    fn seal(&self, op: &str) -> &SideSeal {
        if op == "respond" {
            &self.worker
        } else {
            &self.judge
        }
    }
}

impl Provider for SealedSide {
    fn reports_skill_delivery(&self) -> bool {
        self.inner.reports_skill_delivery()
    }

    fn supervises_lost_turns(&self) -> bool {
        self.inner.supervises_lost_turns()
    }

    fn reset_telemetry(&self) {
        self.inner.reset_telemetry()
    }

    fn set_history_scope(&self, scope: Option<&crate::HistoryScope>) {
        self.inner.set_history_scope(scope)
    }

    fn set_judge_label(&self, label: &str) {
        self.inner.set_judge_label(label)
    }

    fn conversation_opened(&self, worktree: &str) {
        self.inner.conversation_opened(worktree)
    }

    fn set_judged_file(&self, file: Option<&crate::JudgedFile>) {
        self.inner.set_judged_file(file)
    }

    fn take_judge_link(&self) -> Option<crate::JudgeLink> {
        self.inner.take_judge_link()
    }

    fn take_judge_tools(&self) -> Vec<crate::JudgeTools> {
        self.inner.take_judge_tools()
    }

    fn invocation_telemetry(&self) -> Vec<crate::InvocationTelemetry> {
        self.inner.invocation_telemetry()
    }

    fn spawned_processes(&self) -> Vec<crate::SpawnedProcess> {
        self.inner.spawned_processes()
    }

    fn supervisor_control(&self) -> crate::ControlOutcome {
        self.inner.supervisor_control()
    }

    fn take_judge_decisions(&self) -> Vec<crate::JudgeDecision> {
        self.inner.take_judge_decisions()
    }

    fn turn_control(
        &self,
        party: crate::Party,
        session: &str,
        cwd: &str,
    ) -> Option<crate::ControlAddress> {
        self.inner.turn_control(party, session, cwd)
    }

    fn control(&self) -> crate::ControlOutcome {
        self.inner.control()
    }

    fn respond(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
    ) -> crate::Result<AssistantTurn> {
        self.seal("respond")
            .guard("respond", || self.inner.respond(skill, messages, session))
    }

    fn respond_streaming(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(&ToolEvent) -> ControlFlow<()>,
    ) -> crate::Result<AssistantTurn> {
        self.seal("respond").guard("respond", || {
            self.inner
                .respond_streaming(skill, messages, session, on_event)
        })
    }

    fn respond_observing(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(&ActionEvent) -> ControlFlow<()>,
    ) -> crate::Result<AssistantTurn> {
        self.seal("respond").guard("respond", || {
            self.inner
                .respond_observing(skill, messages, session, on_event)
        })
    }

    fn respond_with_history(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(crate::HarnessEvent<'_>) -> ControlFlow<()>,
    ) -> crate::Result<AssistantTurn> {
        self.seal("respond").guard("respond", || {
            self.inner
                .respond_with_history(skill, messages, session, on_event)
        })
    }

    fn supervise_observing(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
        evidence: EvidenceContext<'_>,
        on_history: &mut dyn FnMut(&oneharness_core::io::run::RunBegun) -> ControlFlow<()>,
    ) -> crate::Result<SupervisorTurn> {
        self.seal("supervisor").guard("supervisor", || {
            self.inner
                .supervise_observing(query, messages, session, evidence, on_history)
        })
    }

    fn simulate_user(
        &self,
        persona: &str,
        messages: &[Message],
        session: Option<&str>,
    ) -> crate::Result<UserTurn> {
        self.seal("user").guard("user", || {
            self.inner.simulate_user(persona, messages, session)
        })
    }

    fn supervise(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
    ) -> crate::Result<SupervisorTurn> {
        self.seal("supervisor").guard("supervisor", || {
            self.inner.supervise(query, messages, session)
        })
    }

    fn supervise_with_evidence(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
        evidence: EvidenceContext<'_>,
    ) -> crate::Result<SupervisorTurn> {
        self.seal("supervisor").guard("supervisor", || {
            self.inner
                .supervise_with_evidence(query, messages, session, evidence)
        })
    }

    fn judge(&self, query: &JudgeQuery<'_>, messages: &[Message]) -> crate::Result<JudgeVerdict> {
        self.seal("judge")
            .guard("judge", || self.inner.judge(query, messages))
    }

    fn judge_with_evidence(
        &self,
        query: &JudgeQuery<'_>,
        messages: &[Message],
        evidence: EvidenceContext<'_>,
    ) -> crate::Result<JudgeVerdict> {
        self.seal("judge").guard("judge", || {
            self.inner.judge_with_evidence(query, messages, evidence)
        })
    }

    fn assess(&self, prompt: &str, messages: &[Message]) -> crate::Result<Assessment> {
        self.seal("assess")
            .guard("assess", || self.inner.assess(prompt, messages))
    }

    fn assess_with_evidence(
        &self,
        prompt: &str,
        messages: &[Message],
        evidence: EvidenceContext<'_>,
    ) -> crate::Result<Assessment> {
        self.seal("assess").guard("assess", || {
            self.inner.assess_with_evidence(prompt, messages, evidence)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::JudgeSpec;
    use super::*;

    #[test]
    fn builds_oneharness_and_command_backends() {
        let oh = AnyProvider::build(&ProviderSpec::Oneharness {
            bin: Some("oneharness".into()),
            judge_config: Some("oneharness.judge.toml".into()),
            worker_config: None,
            instructions: None,
            events: None,
            stream: false,
            control: false,
            mock_harness: Vec::new(),
        })
        .unwrap();
        assert!(matches!(oh, AnyProvider::Oneharness(_)));

        let cmd = AnyProvider::build(&ProviderSpec::Command {
            command: vec!["prov".into()],
        })
        .unwrap();
        assert!(matches!(cmd, AnyProvider::Command(_)));
    }

    #[test]
    fn empty_command_argv_is_rejected() {
        let result = AnyProvider::build(&ProviderSpec::Command { command: vec![] });
        assert!(matches!(result, Err(CliError::Config(_))));
    }

    #[test]
    fn build_split_composes_children() {
        let spec = ProviderSpec::Split {
            skill: Box::new(ProviderSpec::Oneharness {
                bin: Some("oneharness".into()),
                judge_config: None,
                worker_config: None,
                instructions: None,
                events: None,
                stream: true,
                control: false,
                mock_harness: Vec::new(),
            }),
            judges: vec![
                JudgeSpec {
                    label: "command".into(),
                    provider: ProviderSpec::Command {
                        command: vec!["judge".into()],
                    },
                },
                JudgeSpec {
                    label: "reviewer".into(),
                    provider: ProviderSpec::Oneharness {
                        bin: None,
                        judge_config: None,
                        worker_config: None,
                        instructions: None,
                        events: None,
                        stream: false,
                        control: false,
                        mock_harness: Vec::new(),
                    },
                },
            ],
            allow_writable_judges: false,
        };
        let provider = AnyProvider::build(&spec).unwrap();
        let AnyProvider::Split { judges, .. } = &provider else {
            panic!("a split");
        };
        // The panel carries each judge's label and kind, in list order.
        let named: Vec<(&str, &str)> = judges
            .judges()
            .iter()
            .map(|j| (j.label(), j.kind()))
            .collect();
        assert_eq!(named, [("command", "command"), ("reviewer", "oneharness")]);
        // A judge whose backend cannot be built fails the whole build.
        let broken = ProviderSpec::Split {
            skill: Box::new(ProviderSpec::Command {
                command: vec!["s".into()],
            }),
            judges: vec![JudgeSpec {
                label: "j".into(),
                provider: ProviderSpec::Command { command: vec![] },
            }],
            allow_writable_judges: false,
        };
        assert!(matches!(
            AnyProvider::build(&broken),
            Err(CliError::Config(_))
        ));
    }

    /// A seal over a domain of its own under the system temporary directory,
    /// the vault that seal keeps a side's words in, and the directory to remove.
    fn seal_in(
        name: &str,
    ) -> (
        SideSeal,
        std::sync::Arc<crate::sealed::Vault>,
        std::path::PathBuf,
    ) {
        use oneharness_core::io::confidentiality::Domain;

        let root = std::env::temp_dir().join(format!(
            "onejudge-sealed-side-unit-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let declaration = serde_json::from_value(serde_json::json!({
            "root": root.join("domain"),
            "key": { "file": root.join("domain.key") },
            "billing": "api-key",
        }))
        .expect("a domain declaration");
        let domain = Domain::new("unit-sealed".to_string(), declaration).expect("a domain");
        domain.init().expect("a fresh root and key");
        let live = domain.open_live(name).expect("a live area");
        let vault = std::sync::Arc::<crate::sealed::Vault>::default();
        let seal = SideSeal::new("conversation", domain.name(), &live, vault.clone());
        (seal, vault, root)
    }

    #[test]
    fn every_call_of_a_sealed_side_fails_as_its_classification_and_keeps_the_words() {
        use crate::{JudgeKind, TurnOutcome};

        // The backend is real and cannot start: its failure names the program,
        // which is the content a sealed side must not hand back.
        const PROGRAM: &str = "/nonexistent/qzcanary-sealed-side-program";
        let (seal, vault, scratch) = seal_in("every-call");
        // A seal prints as its side and domain: never its environment or the
        // live area's path, which are under the domain root.
        let printed = format!("{seal:?}");
        assert!(printed.contains("conversation") && printed.contains("unit-sealed"));
        assert!(
            !printed.contains(&scratch.display().to_string()),
            "{printed}"
        );
        let backend =
            AnyProvider::Command(CommandProvider::new(vec![PROGRAM.to_string()]).unwrap());
        let side = backend.sealed(&seal);
        assert!(matches!(side, AnyProvider::Sealed(_)));

        let skill = SkillRef {
            name: "demo",
            dir: ".",
            instructions: "",
            required_skills: &[],
        };
        let supervisor = SupervisorQuery {
            task: "task",
            persona: "reviewer",
            done_when: None,
            worktree: ".",
            history_name: "unused",
            notes: &[],
            turn: TurnOutcome::Taken,
            turn_index: 1,
        };
        let judge = JudgeQuery {
            kind: JudgeKind::Boolean,
            criterion: "done",
            scale: None,
        };
        let evidence = EvidenceContext::default();
        let message = |error: crate::Error| error.to_string();
        let failed: Vec<(&str, String)> = vec![
            (
                "worker",
                side.respond(&skill, &[], None).map(drop).unwrap_err(),
            ),
            (
                "worker",
                side.respond_streaming(&skill, &[], None, &mut |_| ControlFlow::Continue(()))
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "worker",
                side.respond_observing(&skill, &[], None, &mut |_| ControlFlow::Continue(()))
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "worker",
                side.respond_with_history(&skill, &[], None, &mut |_| ControlFlow::Continue(()))
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.simulate_user("persona", &[], None)
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.supervise(&supervisor, &[], None)
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.supervise_with_evidence(&supervisor, &[], None, evidence)
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.supervise_observing(&supervisor, &[], None, evidence, &mut |_| {
                    ControlFlow::Continue(())
                })
                .map(drop)
                .unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.judge(&judge, &[]).map(drop).unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.judge_with_evidence(&judge, &[], evidence)
                    .map(drop)
                    .unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.assess("prompt", &[]).map(drop).unwrap_err(),
            ),
            (
                "judge[oneharness]",
                side.assess_with_evidence("prompt", &[], evidence)
                    .map(drop)
                    .unwrap_err(),
            ),
        ]
        .into_iter()
        .map(|(label, error)| (label, message(error)))
        .collect();
        for (label, error) in &failed {
            // The side's label and the error kind, and no word of the failure.
            assert!(
                error.ends_with(&format!("sealed side {label} failed: kind=spawn")),
                "{error}"
            );
            assert!(!error.contains("qzcanary"), "{error}");
        }

        // What does not fail is the backend's own answer, unchanged.
        side.reset_telemetry();
        side.set_history_scope(None);
        side.set_judge_label("scan");
        side.set_judged_file(None);
        side.conversation_opened(".");
        assert!(!side.reports_skill_delivery());
        assert!(side.supervises_lost_turns());
        assert!(side.take_judge_link().is_none());
        assert!(side.take_judge_tools().is_empty());
        assert!(side.take_judge_decisions().is_empty());
        assert!(side.invocation_telemetry().is_empty());
        assert!(side.spawned_processes().is_empty());
        assert!(side
            .turn_control(crate::Party::Worker, "session", ".")
            .is_none());
        assert!(side.control().address().is_none());
        assert!(side.supervisor_control().address().is_none());

        // And every failure's words are kept for the sealed report.
        let kept = vault.document(serde_json::json!({})).to_string();
        assert!(kept.matches(PROGRAM).count() >= failed.len(), "{kept}");
        let _ = std::fs::remove_dir_all(scratch);
    }
}
