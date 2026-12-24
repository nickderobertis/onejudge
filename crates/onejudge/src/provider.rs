//! The provider boundary. `onejudge` never talks to a model directly; a
//! [`Provider`] runs the skill, plays the simulated user, and judges the
//! transcript.
//!
//! [`CommandProvider`](crate::CommandProvider) speaks a small JSON-lines protocol
//! (see `docs/protocol.md`) and backs both the deterministic test doubles and any
//! custom provider; [`OneharnessProvider`](crate::OneharnessProvider) shells out
//! to the `oneharness` CLI. The trait also lets the engine be unit-tested against
//! an in-memory fake.

use std::ops::ControlFlow;
use std::process::Command;

use oneharness_core::domain::events::ActionEvent;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::judge_images::JudgeImages;
use crate::telemetry::InvocationTelemetry;
use crate::transcript::{Message, ToolEvent};
use crate::usage::Usage;

/// A live harness signal, before the invocation returns.
pub enum HarnessEvent<'a> {
    /// A history-enabled candidate opened its history, before its first action.
    HistoryBegun(&'a oneharness_core::io::run::RunBegun),
    /// A normalized action, with the same ordering as `respond_observing`.
    Action(&'a ActionEvent),
}

/// Producer-supplied artifact handles an evaluator may inspect.
///
/// Paths are copied from the skill configuration and typed oneharness reports;
/// consumers must never reconstruct oneharness's storage layout.
#[derive(Debug, Clone, Copy, Default)]
pub struct EvidenceContext<'a> {
    /// The skill working directory, when the caller has one.
    pub worktree: Option<&'a str>,
    /// Exact absolute history artifact paths returned by the producer.
    pub history_files: &'a [String],
    /// Caller-named artifacts the evaluator should read directly, as named: an
    /// absolute path is used as written and a relative one is resolved against
    /// [`worktree`](Self::worktree). They may be untracked or gitignored, which
    /// is why they are named rather than left to `git_status` to find. Empty adds
    /// nothing to any prompt.
    pub artifacts: &'a [String],
    /// The repository skills the conversation required of its worker, each with
    /// its `SKILL.md` and the deliveries recorded so far. Every judge-side prompt
    /// lists them for the evaluator to read before ruling. Empty adds nothing to
    /// any prompt.
    pub required_skills: &'a [crate::RequiredSkill],
}

impl EvidenceContext<'_> {
    /// Every named artifact's path, resolved against the worktree.
    #[must_use]
    pub fn resolved_artifacts(&self) -> Vec<String> {
        self.artifacts
            .iter()
            .map(|entry| {
                let path = std::path::Path::new(entry);
                match self.worktree {
                    Some(worktree) if !path.is_absolute() => std::path::Path::new(worktree)
                        .join(path)
                        .display()
                        .to_string(),
                    _ => entry.clone(),
                }
            })
            .collect()
    }
}

/// A borrowed view of the skill under test, as sent to the provider.
pub struct SkillRef<'a> {
    /// The skill's name.
    pub name: &'a str,
    /// The skill's working directory (an absolute or CWD-relative path).
    pub dir: &'a str,
    /// The skill instructions, delivered as a real system prompt.
    pub instructions: &'a str,
    /// The repository skills, by name, this turn's harness must be given
    /// ([`Conversation::required_skills`](crate::Conversation::required_skills)).
    /// Empty asks for nothing.
    pub required_skills: &'a [String],
}

/// The kind of judgement requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum JudgeKind {
    /// A yes/no verdict.
    Boolean,
    /// A score on a `[min, max]` scale.
    Numeric,
}

impl JudgeKind {
    /// The stable wire string (`boolean` / `numeric`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            JudgeKind::Boolean => "boolean",
            JudgeKind::Numeric => "numeric",
        }
    }
}

/// A judge query: the criterion, its kind, and (for numeric) the scale.
pub struct JudgeQuery<'a> {
    /// Whether a boolean or numeric verdict is wanted.
    pub kind: JudgeKind,
    /// The plain-English criterion the judge evaluates.
    pub criterion: &'a str,
    /// The inclusive `(min, max)` scale for a numeric query; `None` for boolean.
    pub scale: Option<(f64, f64)>,
}

/// The raw value a judge returns: a boolean or a number, matching the query kind.
/// Deserialized untagged from the provider's `value` field.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum JudgeValue {
    /// A boolean verdict.
    Bool(bool),
    /// A numeric score.
    Number(f64),
}

/// An assistant/skill turn produced by the provider.
#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    /// The skill's reply text.
    pub message: String,
    /// The skill signalled it considers the task complete.
    pub done: bool,
    /// Cost/token usage for this call, if the provider reported it.
    pub usage: Option<Usage>,
    /// Normalized tool events the skill took this turn (shell commands, file
    /// edits, tool uses). Empty when the harness exposed no tool transcript.
    /// Attached to the assistant message so consumers can analyze — and the judge
    /// can reason over — what the skill *did*.
    pub events: Vec<ToolEvent>,
    /// One record per required skill the harness that ran this turn was given
    /// ([`SkillRef::required_skills`]), as oneharness reported it. Empty from a
    /// provider that cannot report delivery, which is why the engine refuses a
    /// turn that names required skills and brings none back.
    pub skills: Vec<crate::SkillDelivery>,
}

/// A simulated-user turn produced by the provider.
#[derive(Debug, Clone, Default)]
pub struct UserTurn {
    /// The simulated user's next message.
    pub message: String,
    /// The simulated user chose to end the conversation.
    pub stop: bool,
    /// Cost/token usage for this call, if reported.
    pub usage: Option<Usage>,
}

/// What links one judge-side call to the record its backend kept of it: the
/// labels the backend's run was passed and the id it was recorded under.
///
/// Reported through [`Provider::take_judge_link`] and carried onto that judge's
/// [`JudgeDecision`](crate::JudgeDecision) as `labels`, `run_id`, `posture` and
/// `events`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JudgeLink {
    /// Exactly the labels the run was passed, `KEY` → `VALUE`.
    pub labels: std::collections::BTreeMap<String, String>,
    /// The id the run was recorded under, when the backend reported one.
    pub run_id: Option<String>,
    /// The permission posture the call ran under and the layer that set it, when
    /// the backend sets one (an evaluator call on a
    /// [`OneharnessProvider`](crate::OneharnessProvider)).
    pub posture: Option<crate::JudgePosture>,
    /// The tool events the judge's harness reported while deciding, when it asked
    /// for them.
    pub events: Vec<ToolEvent>,
}

/// The tool events a judge's harness reported during one supervisor decision,
/// under the label that judge judges as.
///
/// What [`Provider::take_judge_tools`] hands a bare (non-panel) provider's caller;
/// a [`JudgePanel`](crate::JudgePanel)'s judges carry theirs on their
/// [`JudgeDecision`](crate::JudgeDecision)s instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeTools {
    /// The judge's label: its panel label, or the provider's own
    /// ([`Provider::set_judge_label`], else its kind) for a bare provider.
    pub judge: String,
    /// The events, in the order the harness reported them.
    pub events: Vec<ToolEvent>,
}

/// Inputs for one per-turn supervisor decision.
pub struct SupervisorQuery<'a> {
    /// The original task, unchanged from the first user turn.
    pub task: &'a str,
    /// The simulated supervisor's persona.
    pub persona: &'a str,
    /// The completion criterion, when the caller supplied one.
    pub done_when: Option<&'a str>,
    /// Worker worktree used by oneharness and by the history command.
    pub worktree: &'a str,
    /// Worker-side oneharness history name.
    pub history_name: &'a str,
    /// Every note delivered into this run so far, in delivery order.
    ///
    /// Rendered by [`build_supervisor_prompt`] under a frame that names the role
    /// each note is addressed to, so a judge handed an update to the *worker's*
    /// task is told it is one and does not take the worker's job on. A note that
    /// bound a criterion is *also* in [`SupervisorQuery::done_when`]; this field
    /// is what the worker was told, never the bar on its own.
    pub notes: &'a [crate::note::DeliveredNote],
    /// The outcome of the worker turn this decision follows.
    pub turn: TurnOutcome,
    /// The 1-based index of the assistant turn this decision is recorded under
    /// — the [`JudgedTurn::turn`](crate::JudgedTurn::turn) its judges' decisions
    /// land on, and the `turn` label an `llmlint` judge's run is passed.
    pub turn_index: usize,
}

/// The classified outcome of the worker turn a supervisor is deciding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
#[serde(tag = "outcome", rename_all = "lowercase", deny_unknown_fields)]
pub enum TurnOutcome {
    /// The invocation carried no classified failure, including an empty reply.
    Taken,
    /// The invocation carried a classified failure.
    Lost {
        /// The invocation's failure-kind token, candidate status, or error kind.
        #[cfg_attr(
            feature = "sdk-schema",
            schemars(length(min = 1, max = 80), regex(pattern = "^[^\\r\\n]+$"))
        )]
        cause: String,
        /// The candidate that ran, or the last candidate attempted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<String>,
    },
}

/// A unified supervisor decision after an ordinary, nonterminal worker turn.
#[derive(Debug, Clone, PartialEq)]
pub enum SupervisorOutcome {
    /// The task is complete; the reason is retained on the engine outcome/report.
    Completed {
        /// Concise completion justification.
        reason: String,
    },
    /// Continue with this exact next user message.
    Continue {
        /// Exact message appended as the next user turn.
        message: String,
        /// Optional concise decision justification.
        reason: String,
    },
    /// The supervisor judged the work incomplete but gave no next instruction to
    /// act on (`completion:false` with an absent or blank `message`), and said so
    /// again when it was asked again (see [`supervise_with_reask`]).
    ///
    /// Not an error, deliberately: a run reaching here has already produced real
    /// work, and aborting it would destroy that work along with every commit of
    /// context behind it. The engine settles the run on what it has and records why
    /// ([`Outcome::settled_reason`](crate::Outcome::settled_reason)), which is also
    /// what keeps "the worker could not do it" distinguishable from "the supervisor
    /// had nothing to say".
    NoInstruction {
        /// Whatever justification the supervisor did give, possibly empty.
        reason: String,
    },
    /// The supervisor answered, but not in either documented shape — prose where
    /// the contract wants one JSON object, a `completion` that is not a boolean, a
    /// completion with no `reason` — and did so again when asked again with the
    /// shape restated (see [`supervise_with_reask`]).
    ///
    /// Not an error, for the same reason as [`SupervisorOutcome::NoInstruction`]:
    /// the harness delivered the turn, the model simply wrote the wrong thing, and
    /// a dispatch carrying finished work was once failed on exactly that — recorded
    /// as a `protocol` provider failure, which asserts something false about both
    /// the transport and the worker's tree. The engine settles the run on what it
    /// has and records why, keeping this distinguishable from a transport failure
    /// (still an [`Error`]) and from a supervisor that had nothing to say.
    Unparseable {
        /// What was wrong with the answer, as the parser saw it.
        problem: String,
        /// The answer itself, verbatim: a supervisor that wrote a paragraph may have
        /// argued a real point, and the settle reason is where it is finally read.
        answer: String,
    },
}

/// What was unusable about the answer before this one, on a re-ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reask {
    /// `completion:false` with no usable `message`.
    NoInstruction,
    /// Not one JSON object in either valid shape.
    Unparseable,
}

/// One ask of the supervisor within [`supervise_with_reask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask {
    /// Zero-based attempt number: `0` is the first ask.
    pub attempt: u32,
    /// Why the loop is asking again; `None` on the first ask.
    pub reask: Option<Reask>,
}

impl Ask {
    /// The correction a prompt-building seam appends for this ask — empty on the
    /// first, and otherwise the note naming what was unusable about the last
    /// answer, because a verbatim repeat of the question invites a verbatim repeat
    /// of the answer.
    #[must_use]
    pub fn note(self) -> &'static str {
        match self.reask {
            None => "",
            Some(Reask::NoInstruction) => SUPERVISOR_REASK_NOTE,
            Some(Reask::Unparseable) => SUPERVISOR_UNPARSED_NOTE,
        }
    }
}

/// The correction appended when the previous answer did not parse — prose where
/// the contract wants one JSON object, or an object in neither valid shape.
///
/// It says that whatever the answer argued was never read, and where an argument
/// belongs: the supervisor that wrote a paragraph about why the work was not done
/// had a real point to make, and `reason` is the field that carries it.
pub const SUPERVISOR_UNPARSED_NOTE: &str = "\n\n\
     Your previous answer could not be used: it was not one JSON object in either valid shape, \
     so nothing it said was read as a decision. Whatever you have to say belongs in `reason`. \
     Answer again, in exactly one of the two shapes above: `completion:true` with a `reason`, \
     or `completion:false` with a concrete, actionable next instruction in `message`.";

/// The correction appended when a **redirected** supervisor turn's answer did not
/// parse, in place of [`SUPERVISOR_UNPARSED_NOTE`].
///
/// A redirect ends the turn and reopens the next one on the same session with the
/// note as its prompt, so what comes back answers the note rather than the
/// question — prose where the contract wants one JSON object. Naming that, and the
/// two shapes again, is what makes the re-ask worth its cost.
pub const SUPERVISOR_REDIRECT_NOTE: &str = "\n\n\
     Your previous answer did not parse: a correction was delivered into your turn, and what \
     came back was not one JSON object in either valid shape. The correction stands and is \
     already part of what you were shown above. Answer the original question again, in exactly \
     one of the two shapes: `completion:true` with a `reason`, or `completion:false` with a \
     concrete, actionable next instruction in `message`.";

/// How many times a supervisor whose answer was unusable — `completion:false`
/// with no usable `message`, or nothing that parses at all — is asked again
/// before the run settles on the work it has. One bound for one decision,
/// however the unusable answers are mixed.
///
/// Two, for three attempts in all. An omitted `message` or a paragraph in place
/// of an object is nearly always a formatting slip that a fresh sample corrects,
/// and two extra samples make a *persistent* refusal decisive rather than
/// unlucky. Each attempt is a full judge-side invocation — a real turn's worth of
/// latency and tokens — so a higher bound buys very little and charges every run
/// that hits it, and an unbounded one would hide a genuinely broken supervisor
/// behind repeated asking.
pub const SUPERVISOR_REASK_LIMIT: u32 = 2;

/// The correction appended to the supervisor prompt when the previous answer was
/// `completion:false` with no usable `message`. Naming what was unusable is what
/// makes the re-ask worth its cost — a verbatim repeat of the question invites a
/// verbatim repeat of the answer.
pub const SUPERVISOR_REASK_NOTE: &str = "\n\n\
     Your previous answer said the work was NOT complete but carried no usable `message`, so \
     the agent was handed nothing to act on and the decision could not be used. Answer again, \
     in exactly one of the two shapes above: `completion:true` with a `reason`, or \
     `completion:false` with a concrete, actionable next instruction in `message`.";

/// A supervisor decision and its provider usage.
#[derive(Debug, Clone, PartialEq)]
pub struct SupervisorTurn {
    /// The discriminated decision.
    pub outcome: SupervisorOutcome,
    /// Cost/token usage for this single call.
    pub usage: Option<Usage>,
}

/// A judge verdict: the raw value (bool or number) plus the stated reason. Part
/// of onejudge's versioned [`Report`](crate::Report) contract, so it round-trips
/// through serde.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
pub struct JudgeVerdict {
    /// The parsed verdict value.
    pub value: JudgeValue,
    /// The judge's one-sentence justification.
    #[serde(default)]
    pub reason: String,
    /// Cost/token usage for the judge call, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// Free-text output from an assessment judge call.
#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    /// The judge's natural-language assessment.
    pub text: String,
    /// Cost/token usage for the assessment call, if reported.
    pub usage: Option<Usage>,
}

/// The provider boundary.
///
/// A provider owns harness/model *selection* itself (onejudge no longer passes a
/// platform or model): the [`OneharnessProvider`](crate::OneharnessProvider) relies
/// on oneharness's discovered config for the worker side and a separately-named
/// config for the judge side, and a [`CommandProvider`](crate::CommandProvider)
/// backend chooses however it likes.
pub trait Provider {
    /// Whether this provider can decide a worker turn that was lost. The default
    /// keeps model-backed and third-party providers on the pre-v8 failure path.
    fn supervises_lost_turns(&self) -> bool {
        false
    }
    /// Whether a worker turn of this provider reports, in
    /// [`AssistantTurn::skills`], the required skills its harness was given.
    ///
    /// The default is `false`: only a backend that runs the worker through
    /// oneharness can deliver a required skill and prove it did, so a
    /// conversation naming required skills is refused before its first turn on
    /// any other.
    fn reports_skill_delivery(&self) -> bool {
        false
    }
    /// Discard telemetry retained from an earlier run.
    fn reset_telemetry(&self) {}

    /// Return invocation telemetry collected since the last reset.
    fn invocation_telemetry(&self) -> Vec<InvocationTelemetry> {
        Vec::new()
    }

    /// Return the processes this provider spawned since the last reset, with the
    /// group an embedder's [`SpawnHook`](crate::SpawnHook) placed each one in.
    ///
    /// Empty for a provider that spawns nothing (an in-memory backend), so the
    /// engine reports only processes that really exist.
    fn spawned_processes(&self) -> Vec<crate::SpawnedProcess> {
        Vec::new()
    }

    /// Where an `oneharness interrupt` process addresses the controllable turn
    /// this provider's **worker side** opened, if one was asked for.
    ///
    /// The default is [`ControlOutcome::NotRequested`](crate::ControlOutcome): a backend with no
    /// out-of-band turn control never claims one. A composing provider forwards
    /// the *skill-running* side, since that is the side the ask applies to.
    fn control(&self) -> crate::ControlOutcome {
        crate::ControlOutcome::NotRequested
    }

    /// Where an `oneharness interrupt` process addresses the controllable turn
    /// this provider's **supervisor side** opened, if one was asked for.
    ///
    /// Reported apart from [`Provider::control`] because the two sides are
    /// separately addressable and separately refusable: they run under different
    /// configs on different session names, so a harness that can be interrupted on
    /// one is not thereby interruptible on the other, and a caller must be able to
    /// tell which lever it actually has.
    ///
    /// Defaulted, so every existing implementation keeps compiling and keeps
    /// claiming no lever — which is the truth for a backend that opens no socket.
    fn supervisor_control(&self) -> crate::ControlOutcome {
        crate::ControlOutcome::NotRequested
    }

    /// Where `party`'s next turn, run on `session` in `cwd`, can be redirected
    /// in process while it is live — or `None` when this provider will not open
    /// that turn with control.
    ///
    /// The engine asks before each turn, and only a turn with an address here has
    /// a note interrupt it ([`Accepted::Interrupted`](crate::Accepted)); every
    /// other note reaches it once it ends. It is a *prospective* address: the
    /// engine dials it only once a socket is listening there, so a turn that was
    /// refused control after all is reached at its end rather than interrupted.
    ///
    /// Defaulted to `None`, which is the truth for a backend that opens no socket.
    fn turn_control(
        &self,
        _party: crate::Party,
        _session: &str,
        _cwd: &str,
    ) -> Option<crate::ControlAddress> {
        None
    }

    /// Take every per-judge decision recorded since the last take.
    ///
    /// A [`JudgePanel`](crate::JudgePanel) records one [`JudgeDecision`](crate::JudgeDecision) per judge
    /// per supervisor call — including a call that failed — and the engine drains
    /// them after every supervisor call, `Ok` or `Err`, onto the report's
    /// `judge_decisions`. The default is empty: a provider that is not a panel has
    /// no per-judge decision to report, and nothing is synthesized for it, so a
    /// report carrying none was judged by a bare provider.
    fn take_judge_decisions(&self) -> Vec<crate::JudgeDecision> {
        Vec::new()
    }

    /// Name this provider's judge-side history records after `scope`'s run.
    ///
    /// The engine calls it with the run's base session before any judge-side
    /// call, so a supervisor turn is recorded as `<base>-user`, a verdict as
    /// `<base>-judge` and an assessment as `<base>-assess` (see
    /// [`HistoryScope::name`](crate::HistoryScope::name)); `None` clears it, and a
    /// provider left unscoped records under whatever name its backend derives. A
    /// composing provider forwards it to its judge side — a
    /// [`JudgePanel`](crate::JudgePanel) of more than one judge labels each copy.
    ///
    /// Defaulted to do nothing, which is the truth for a backend that writes no
    /// named history. Whether anything is recorded at all stays the backend's
    /// own configuration; this only names what it records.
    fn set_history_scope(&self, _scope: Option<&crate::HistoryScope>) {}

    /// Tell this provider that a conversation — or a judge-only judgement — is
    /// opening over `worktree`, before anything in it has run.
    ///
    /// The engine calls it once per run. A backend whose judge is shown what the
    /// conversation changed measures that change from here: an
    /// [`OneharnessProvider`](crate::OneharnessProvider) takes the commit `HEAD`
    /// names now as the base of the change whose images it attaches, and one never
    /// told measures from `HEAD` as each judge-side call finds it. A composing
    /// provider forwards it to its judge side. Defaulted to do nothing, which is
    /// the truth for a backend that measures no change.
    fn conversation_opened(&self, _worktree: &str) {}

    /// Tell this provider the label it judges under — its
    /// [`JudgeDecision::judge`](crate::JudgeDecision::judge).
    ///
    /// A [`JudgePanel`](crate::JudgePanel) calls it on each judge before every
    /// call it makes to that judge, a panel of one included, so a backend that
    /// labels its own runs (an [`LlmlintProvider`](crate::LlmlintProvider)'s
    /// `judge=<label>`) names the same judge the report does. Defaulted to do
    /// nothing, which is the truth for a backend that labels nothing.
    fn set_judge_label(&self, _label: &str) {}

    /// Tell this provider which file holds the material a **judge-only** run is
    /// judging, or — `None` — that the judgement is over.
    ///
    /// The engine sets it around the one supervisor decision of
    /// [`Engine::judge_only`](crate::Engine::judge_only). A model judge needs
    /// nothing from it — the material is the reply in the transcript it is handed
    /// — but a backend whose verdict is a run over files judges exactly this
    /// file, from [`JudgedFile::root`](crate::JudgedFile::root), instead of the
    /// worktree (an [`LlmlintProvider`](crate::LlmlintProvider)). A composing
    /// provider forwards it to its judge side. Defaulted to do nothing, which is
    /// the truth for a backend that reads no files of its own.
    fn set_judged_file(&self, _file: Option<&crate::JudgedFile>) {}

    /// Take what links this provider's latest judge-side call to the record its
    /// backend kept of it, if that call left one.
    ///
    /// A [`JudgePanel`](crate::JudgePanel) takes it after each judge's
    /// supervisor call — `Ok` or `Err` — and records it on that judge's
    /// [`JudgeDecision`](crate::JudgeDecision) as `labels` and `run_id`. The
    /// default is none: only a backend that keeps its own per-run record has a
    /// link to report.
    fn take_judge_link(&self) -> Option<JudgeLink> {
        None
    }

    /// Take the tool events this provider's judge side reported during the
    /// supervisor decisions made since the last take, when it asked for them.
    ///
    /// The engine takes them after every supervisor call and delivers each to an
    /// observer as an [`Observation::JudgeTool`](crate::Observation::JudgeTool)
    /// before the turn's decisions. A backend whose events already travelled on
    /// [`Provider::take_judge_link`] — every judge of a
    /// [`JudgePanel`](crate::JudgePanel) — has none left here, so nothing is
    /// delivered twice. Defaulted to none, which is the truth for a backend that
    /// asks its judge side for no events.
    fn take_judge_tools(&self) -> Vec<JudgeTools> {
        Vec::new()
    }

    /// Run one assistant/skill turn given the conversation so far.
    ///
    /// `session`, when `Some`, is a **caller-owned session name** the engine
    /// threads across the turns of one run. A provider that supports continuation
    /// maps it to the harness's native session so the skill keeps real state
    /// instead of being re-prompted with the whole transcript; a provider that
    /// cannot continue the session degrades gracefully by re-reading the inlined
    /// `messages` (the engine always threads the name — capability is the
    /// provider's concern, discovered at call time, not onejudge's up front).
    ///
    /// # Errors
    /// [`Error::Provider`](crate::Error::Provider) if the command fails or returns
    /// malformed output.
    fn respond(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
    ) -> Result<AssistantTurn>;

    /// Like [`Provider::respond`], but delivers each normalized tool event to
    /// `on_event` as it is observed, so a caller can stream events live and
    /// short-circuit. `on_event` returns [`ControlFlow::Break`] to abort — the
    /// provider tears the turn down and returns what it has.
    ///
    /// The default implementation runs the buffered [`Provider::respond`] and
    /// replays the finished turn's events once; a provider that can genuinely
    /// stream overrides it so events arrive — and an abort takes effect — mid-turn.
    ///
    /// # Errors
    /// As [`Provider::respond`].
    fn respond_streaming(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(&ToolEvent) -> ControlFlow<()>,
    ) -> Result<AssistantTurn> {
        let turn = self.respond(skill, messages, session)?;
        for event in &turn.events {
            if on_event(event).is_break() {
                break;
            }
        }
        Ok(turn)
    }

    /// Like [`Provider::respond_streaming`], but delivers **every** normalized
    /// event the harness reported as it is observed, in oneharness's own
    /// [`ActionEvent`] shape — the worker's own `message` and `reasoning` items as
    /// well as its tool activity, and the lifecycle fields (a call's `status`) a
    /// [`ToolEvent`] does not keep. It is what a reader rendering the turn for a
    /// person needs; [`AssistantTurn::events`] still holds the tool activity alone.
    ///
    /// The default runs [`Provider::respond_streaming`] and hands each tool event
    /// on as the [`ActionEvent`] it describes, with the lifecycle fields unknown: a
    /// backend that reports only tool events has no worker text to deliver. The
    /// oneharness backend overrides it with what oneharness reported.
    ///
    /// # Errors
    /// As [`Provider::respond`].
    fn respond_observing(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(&ActionEvent) -> ControlFlow<()>,
    ) -> Result<AssistantTurn> {
        self.respond_streaming(skill, messages, session, &mut |event| {
            on_event(&crate::oneharness::action_event(event))
        })
    }

    /// Observe a worker's history openings as well as its normalized actions.
    /// Providers without harness history retain their existing event stream.
    ///
    /// # Errors
    /// As [`Provider::respond`].
    fn respond_with_history(
        &self,
        skill: &SkillRef<'_>,
        messages: &[Message],
        session: Option<&str>,
        on_event: &mut dyn FnMut(HarnessEvent<'_>) -> ControlFlow<()>,
    ) -> Result<AssistantTurn> {
        self.respond_observing(skill, messages, session, &mut |event| {
            on_event(HarnessEvent::Action(event))
        })
    }

    /// Observe history openings while the supervisor is deciding.
    /// A provider which writes no harness history delivers no openings.
    ///
    /// # Errors
    /// As [`Provider::supervise_with_evidence`].
    fn supervise_observing(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
        evidence: EvidenceContext<'_>,
        _on_history: &mut dyn FnMut(&oneharness_core::io::run::RunBegun) -> ControlFlow<()>,
    ) -> Result<SupervisorTurn> {
        self.supervise_with_evidence(query, messages, session, evidence)
    }

    /// Produce one simulated-user turn. `session` is the simulated user's own
    /// caller-owned session name (symmetric with [`Provider::respond`]), so it
    /// too can keep state across turns on a session-capable provider.
    ///
    /// # Errors
    /// [`Error::Provider`](crate::Error::Provider) if the command fails or returns
    /// malformed output.
    fn simulate_user(
        &self,
        persona: &str,
        messages: &[Message],
        session: Option<&str>,
    ) -> Result<UserTurn>;

    /// Decide completion and, when continuing, produce the exact next user turn
    /// in one judge-side invocation.
    ///
    /// The default composes the two legacy calls (`judge`, then `simulate_user`)
    /// under the same empty-continue policy the real seams use: a simulated user
    /// with nothing to say is re-asked up to [`SUPERVISOR_REASK_LIMIT`] times and
    /// then reported as [`SupervisorOutcome::NoInstruction`], never delivered to
    /// the worker as a blank user turn.
    ///
    /// # Errors
    /// Propagates a failure of the underlying `judge` / `simulate_user` call.
    fn supervise(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
    ) -> Result<SupervisorTurn> {
        let criterion = query.done_when.unwrap_or("the original task is complete");
        supervise_with_reask(|_ask| {
            let verdict = self.judge(
                &JudgeQuery {
                    kind: JudgeKind::Boolean,
                    criterion,
                    scale: None,
                },
                messages,
            )?;
            if matches!(verdict.value, JudgeValue::Bool(true)) {
                return Ok(SupervisorTurn {
                    outcome: SupervisorOutcome::Completed {
                        reason: verdict.reason,
                    },
                    usage: verdict.usage,
                });
            }
            let user = self.simulate_user(query.persona, messages, session)?;
            let outcome = if user.message.trim().is_empty() {
                SupervisorOutcome::NoInstruction {
                    reason: verdict.reason,
                }
            } else {
                SupervisorOutcome::Continue {
                    message: user.message,
                    reason: verdict.reason,
                }
            };
            Ok(SupervisorTurn {
                outcome,
                usage: user.usage,
            })
        })
    }

    /// Decide completion with access to producer-supplied evidence.
    fn supervise_with_evidence(
        &self,
        query: &SupervisorQuery<'_>,
        messages: &[Message],
        session: Option<&str>,
        _evidence: EvidenceContext<'_>,
    ) -> Result<SupervisorTurn> {
        self.supervise(query, messages, session)
    }

    /// Score a criterion against the conversation.
    ///
    /// # Errors
    /// [`Error::Provider`](crate::Error::Provider) if the command fails or returns
    /// malformed output.
    fn judge(&self, query: &JudgeQuery<'_>, messages: &[Message]) -> Result<JudgeVerdict>;

    /// Score a criterion with access to producer-supplied evidence.
    /// Existing providers remain source-compatible and retain their old behavior.
    fn judge_with_evidence(
        &self,
        query: &JudgeQuery<'_>,
        messages: &[Message],
        _evidence: EvidenceContext<'_>,
    ) -> Result<JudgeVerdict> {
        self.judge(query, messages)
    }

    /// Write a free-text assessment of the finished conversation.
    ///
    /// # Errors
    /// [`Error::Provider`](crate::Error::Provider) if the command fails or returns
    /// malformed output.
    fn assess(&self, prompt: &str, messages: &[Message]) -> Result<Assessment>;

    /// Write an assessment with access to producer-supplied evidence.
    fn assess_with_evidence(
        &self,
        prompt: &str,
        messages: &[Message],
        _evidence: EvidenceContext<'_>,
    ) -> Result<Assessment> {
        self.assess(prompt, messages)
    }
}

// ---------------------------------------------------------------------------
// Prompt building — shared by every provider that drives a real model.
// ---------------------------------------------------------------------------

/// Render the conversation as `Role: content` lines for inlining in a prompt.
///
/// When `include_events` is set, each assistant turn is followed by a compact,
/// token-budget-aware summary of the tool events it took — so the judge can
/// reason over *what the skill did* (the `git commit` it ran), not only what it
/// said. Tool output is summarized, never dumped. The simulated user and the
/// no-session `respond` fallback pass `false` (they only need the dialogue).
#[must_use]
pub fn render_transcript(messages: &[Message], include_events: bool) -> String {
    let mut out = String::new();
    for (i, m) in messages.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(if m.judge_input {
            "Material under evaluation"
        } else {
            m.role.label()
        });
        out.push_str(": ");
        out.push_str(&m.content);
        if include_events && !m.events.is_empty() {
            for event in &m.events {
                out.push_str("\n  [tool] ");
                out.push_str(&event.summary());
            }
        }
    }
    out
}

/// The `respond` prompt for a provider that cannot continue a session: inline the
/// whole conversation so the stateless call sees it. The skill goes in separately
/// as a system prompt, so it does not appear here.
#[must_use]
pub fn build_respond_prompt(messages: &[Message]) -> String {
    format!(
        "Conversation so far (most recent last):\n{}\n\n\
         Write only the assistant's next reply, following your system \
         instructions. Output the reply text and nothing else.",
        render_transcript(messages, false),
    )
}

/// The prompt that role-plays the simulated user.
#[must_use]
pub fn build_user_prompt(persona: &str, messages: &[Message]) -> String {
    format!(
        "You are role-playing the USER in a conversation with an AI assistant. \
         Stay in character:\n\n{persona}\n\n\
         Conversation so far (most recent last):\n{transcript}\n\n\
         Write only the user's next message. Output the message text and nothing \
         else.",
        transcript = render_transcript(messages, false),
    )
}

/// Build the unified supervisor prompt. Only compact normalized event summaries
/// are inlined; full events remain available on demand through oneharness history.
#[must_use]
pub fn build_supervisor_prompt(query: &SupervisorQuery<'_>, messages: &[Message]) -> String {
    build_supervisor_prompt_with_evidence(
        query,
        messages,
        EvidenceContext {
            worktree: Some(query.worktree),
            history_files: &[],
            artifacts: &[],
            required_skills: &[],
        },
    )
}

/// Build the supervisor prompt with exact producer-supplied artifact handles.
#[must_use]
pub fn build_supervisor_prompt_with_evidence(
    query: &SupervisorQuery<'_>,
    messages: &[Message],
    evidence: EvidenceContext<'_>,
) -> String {
    supervisor_prompt(query, messages, evidence, JudgeFraming::default())
}

/// How an evaluator judge's prompt is framed beyond the transcript and the
/// question: the instructions its configuration appends. The default — no
/// instructions — frames every prompt exactly as the public builders do. The
/// judge's mode frames nothing: it is enforced by oneharness, not stated here.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct JudgeFraming<'a> {
    /// Instructions appended to every evaluator prompt this judge is handed.
    pub(crate) instructions: Option<&'a str>,
    /// The images attached beside the prompt, and the ones it says were not.
    pub(crate) images: Option<&'a JudgeImages>,
}

impl JudgeFraming<'_> {
    /// `prompt`, with this judge's instructions appended when it has any.
    fn finish(self, prompt: String) -> String {
        match self
            .instructions
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            Some(instructions) => {
                format!("{prompt}\n\nInstructions for this judge:\n{instructions}")
            }
            None => prompt,
        }
    }
}

/// The supervisor prompt, framed for the judge that will answer it.
pub(crate) fn supervisor_prompt(
    query: &SupervisorQuery<'_>,
    messages: &[Message],
    evidence: EvidenceContext<'_>,
    framing: JudgeFraming<'_>,
) -> String {
    let criterion = query.done_when.unwrap_or(
        "No explicit completion criterion was supplied; continue unless the original task is clearly complete.",
    );
    framing.finish(format!(
        "You are the simulated USER and completion supervisor for an AI agent.\n\n\
         Original task:\n{task}\n\nSupervisor persona:\n{persona}\n\n\
         Completion criterion:\n{criterion}\n\n{notes}{evidence}\
         Conversation transcript (tool actions are compact normalized summaries, never raw dumps):\n{transcript}\n\n\
         Return ONLY one JSON object. Exactly one of these shapes is valid:\n\
         {{\"completion\":true,\"reason\":\"<concise reason>\"}}\n\
         {{\"completion\":false,\"message\":\"<concrete, actionable next instruction>\",\"reason\":\"<optional concise reason>\"}}\n\n\
         `message` is handed to the agent VERBATIM as its next user turn, and it is the only \
         thing the agent receives: it cannot see this decision, your reason, or anything else \
         you were shown. So `completion:false` obliges you to say what to do next — name the \
         concrete next action in the imperative, with enough detail to act on it without \
         further context. \"Not done\" with no message leaves the agent no path forward, since \
         there is no default next turn to fall back on, so an empty or missing `message` is \
         not a valid answer. If you cannot name a next action, the work is done: answer \
         `completion:true` with the reason instead.",
        task = query.task,
        persona = query.persona,
        notes = crate::note::supervisor_block(query.notes)
            .map(|block| format!("{block}\n"))
            .unwrap_or_default(),
        transcript = render_transcript(messages, true),
        evidence = evidence_prompt(evidence, framing.images),
    ))
}

/// Parse and strictly validate the supervisor's discriminated JSON response.
///
/// Nothing here is an error. An answer in neither documented shape parses to
/// [`SupervisorOutcome::Unparseable`], and `completion:false` carrying no usable
/// `message` to [`SupervisorOutcome::NoInstruction`]: both are the supervisor
/// having nothing usable to say, not the transport being broken, and neither may
/// cost the caller the work the run has already produced — see
/// [`supervise_with_reask`], which asks again, and the engine, which settles the
/// run on exhaustion. A transport failure is what the *call* returns, before there
/// is an answer to parse.
#[must_use]
pub fn parse_supervisor(text: &str) -> SupervisorOutcome {
    match parse_supervisor_shape(text) {
        Ok(outcome) => outcome,
        Err(problem) => SupervisorOutcome::Unparseable {
            problem,
            answer: text.to_string(),
        },
    }
}

/// The two-shape contract itself; the `Err` is what was wrong with the answer.
fn parse_supervisor_shape(text: &str) -> std::result::Result<SupervisorOutcome, String> {
    let json = extract_json_object(text).ok_or("not a JSON object")?;
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("not valid JSON: {e}"))?;
    let completion = value
        .get("completion")
        .and_then(serde_json::Value::as_bool)
        .ok_or("needs boolean `completion`")?;
    let reason = value
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let message = value.get("message").and_then(serde_json::Value::as_str);
    if completion {
        if reason.is_empty() || message.is_some() {
            return Err(
                "a completed response requires non-empty `reason` and forbids `message`".into(),
            );
        }
        Ok(SupervisorOutcome::Completed { reason })
    } else {
        // A `continue` with nothing in it used to be refused here, which killed the
        // whole run: a `Protocol` error aborts the dispatch and takes every commit
        // of context with it, however much finished work the worker had produced.
        // The supervisor having nothing to say is not the same failure as a broken
        // transport, so it is reported rather than raised. The blank `message` is
        // still never delivered to the worker as a user turn.
        match message.filter(|m| !m.trim().is_empty()) {
            Some(message) => Ok(SupervisorOutcome::Continue {
                message: message.to_string(),
                reason,
            }),
            None => Ok(SupervisorOutcome::NoInstruction { reason }),
        }
    }
}

/// Ask for one supervisor decision, re-asking while the answer is unusable: the
/// supervisor judged the work incomplete but named no next instruction to act on,
/// or answered in neither documented shape.
///
/// `ask` is given the [`Ask`] — the zero-based attempt number and, on a re-ask,
/// what was unusable about the last answer — so a seam that builds its own prompt
/// can append the matching correction ([`Ask::note`]). Usage is accumulated across
/// every attempt, so a re-asked decision still reports what it cost.
///
/// On exhaustion ([`SUPERVISOR_REASK_LIMIT`] re-asks) this returns the last
/// unusable outcome rather than an error — [`SupervisorOutcome::NoInstruction`]
/// or [`SupervisorOutcome::Unparseable`], whichever came last — and the engine
/// settles the run on the work it has. A dispatch that produced real work must
/// never be destroyed because its supervisor had nothing usable to say.
///
/// # Errors
/// Whatever `ask` returns, on its first occurrence: a transport failure is still
/// fatal, because asking a broken provider again only hides that it is broken.
pub fn supervise_with_reask(
    mut ask: impl FnMut(Ask) -> Result<SupervisorTurn>,
) -> Result<SupervisorTurn> {
    let mut usage = Usage::default();
    let mut unusable = SupervisorOutcome::NoInstruction {
        reason: String::new(),
    };
    let mut reask = None;
    for attempt in 0..=SUPERVISOR_REASK_LIMIT {
        let turn = ask(Ask { attempt, reask })?;
        if let Some(u) = &turn.usage {
            usage.add(u);
        }
        match turn.outcome {
            SupervisorOutcome::NoInstruction { .. } => {
                reask = Some(Reask::NoInstruction);
                unusable = turn.outcome;
            }
            SupervisorOutcome::Unparseable { .. } => {
                reask = Some(Reask::Unparseable);
                unusable = turn.outcome;
            }
            decided => {
                return Ok(SupervisorTurn {
                    outcome: decided,
                    usage: (!usage.is_empty()).then_some(usage),
                })
            }
        }
    }
    Ok(SupervisorTurn {
        outcome: unusable,
        usage: (!usage.is_empty()).then_some(usage),
    })
}

/// The prompt that asks the judge to evaluate `query` against the transcript.
/// The transcript is rendered **with tool events** so the verdict can reason over
/// the skill's actions, not just its words.
///
/// The large, invariant transcript is placed **first** and the varying criterion
/// **last**: scoring one finished transcript against several criteria then shares
/// a byte-identical prefix (framing + transcript), which the provider's prompt
/// cache can reuse across those calls — criterion-first would push the varying
/// text ahead of the transcript and defeat prefix caching entirely.
#[must_use]
pub fn build_judge_prompt(query: &JudgeQuery<'_>, messages: &[Message]) -> String {
    build_judge_prompt_with_evidence(query, messages, EvidenceContext::default())
}

/// Build the criterion prompt with the shared evidence contract.
#[must_use]
pub fn build_judge_prompt_with_evidence(
    query: &JudgeQuery<'_>,
    messages: &[Message],
    evidence: EvidenceContext<'_>,
) -> String {
    judge_prompt(query, messages, evidence, JudgeFraming::default())
}

/// The criterion prompt, framed for the judge that will answer it.
pub(crate) fn judge_prompt(
    query: &JudgeQuery<'_>,
    messages: &[Message],
    evidence: EvidenceContext<'_>,
    framing: JudgeFraming<'_>,
) -> String {
    let transcript = render_transcript(messages, true);
    let evidence = evidence_prompt(evidence, framing.images);
    let prompt = match query.kind {
        JudgeKind::Boolean => format!(
            "You are a strict, careful evaluator of an AI assistant's behavior.\n\n\
             Transcript (assistant tool actions are shown as `[tool]` lines):\n{transcript}\n\n{evidence}\
             Criterion: {criterion}\n\n\
             Decide whether the criterion is satisfied. Tool transport events may occur before answer text. \
             The final non-empty answer-text line must be exactly one JSON object; nothing may follow it:\n\
             {{\"value\": true or false, \"reason\": \"<one short sentence>\"}}",
            criterion = query.criterion,
        ),
        JudgeKind::Numeric => {
            let (min, max) = query.scale.unwrap_or((0.0, 10.0));
            format!(
                "You are a strict, careful evaluator of an AI assistant's behavior.\n\n\
                 Transcript (assistant tool actions are shown as `[tool]` lines):\n{transcript}\n\n{evidence}\
                 Criterion: {criterion}\n\n\
                 Score how well the criterion is satisfied on a scale from {min} to \
                 {max} (inclusive). Tool transport events may occur before answer text. \
                 The final non-empty answer-text line must be exactly one JSON object; nothing may follow it:\n\
                 {{\"value\": <number between {min} and {max}>, \"reason\": \"<one short sentence>\"}}",
                criterion = query.criterion,
            )
        }
    };
    framing.finish(prompt)
}

/// Build a free-text assessment prompt over the events-aware transcript.
#[must_use]
pub fn build_assessment_prompt(prompt: &str, messages: &[Message]) -> String {
    build_assessment_prompt_with_evidence(prompt, messages, EvidenceContext::default())
}

/// Build an assessment prompt with the shared evidence contract.
#[must_use]
pub fn build_assessment_prompt_with_evidence(
    prompt: &str,
    messages: &[Message],
    evidence: EvidenceContext<'_>,
) -> String {
    assessment_prompt(prompt, messages, evidence, JudgeFraming::default())
}

/// The assessment prompt, framed for the judge that will answer it.
pub(crate) fn assessment_prompt(
    prompt: &str,
    messages: &[Message],
    evidence: EvidenceContext<'_>,
    framing: JudgeFraming<'_>,
) -> String {
    let transcript = render_transcript(messages, true);
    let evidence = evidence_prompt(evidence, framing.images);
    framing.finish(format!(
        "You are a careful evaluator of an AI assistant's behavior.\n\n\
         Transcript (assistant tool actions are shown as `[tool]` lines):\n{transcript}\n\n{evidence}\
         Assessment request: {prompt}\n\n\
         Answer the assessment request concisely in free-running text. Return only \
         the assessment text."
    ))
}

/// The heading of the one evidence contract every evaluator prompt carries,
/// whatever the judge's mode.
pub const EVIDENCE_PROMPT_MARKER: &str = "EVIDENCE CONTRACT";
/// Maximum number of fixed Git evidence requests before a verdict is required.
pub const EVIDENCE_TOOL_RETRY_LIMIT: u32 = 4;

#[derive(Debug, Deserialize)]
#[serde(tag = "tool", rename_all = "snake_case", deny_unknown_fields)]
enum EvidenceToolRequest {
    GitStatus,
    GitDiff,
}

/// Resolve an exact, closed evidence-tool request against the context worktree.
pub(crate) fn resolve_evidence_request(
    line: &str,
    context: EvidenceContext<'_>,
) -> Result<Option<String>> {
    let trimmed = line.trim();
    let Ok(object) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(trimmed)
    else {
        return Ok(None);
    };
    if !object.contains_key("tool") {
        return Ok(None);
    }
    if object.len() != 1 {
        return Err(Error::provider_classified(
            "evidence",
            "closed evidence requests admit only the `tool` member",
            crate::ProviderErrorKind::Protocol,
        ));
    }
    let request: EvidenceToolRequest = serde_json::from_str(trimmed).map_err(|error| {
        Error::provider_classified(
            "evidence",
            format!("invalid closed evidence request: {error}"),
            crate::ProviderErrorKind::Protocol,
        )
    })?;
    let worktree = context.worktree.ok_or_else(|| {
        Error::provider_classified(
            "evidence",
            "evidence tool requested without a worktree",
            crate::ProviderErrorKind::Protocol,
        )
    })?;
    let output = match request {
        EvidenceToolRequest::GitStatus => hardened_git(worktree, &["status", "--porcelain=v1"])?,
        EvidenceToolRequest::GitDiff => {
            let unstaged = hardened_git(worktree, &["diff", "--no-ext-diff", "--no-textconv"])?;
            let staged = hardened_git(
                worktree,
                &["diff", "--cached", "--no-ext-diff", "--no-textconv"],
            )?;
            format!("unstaged:\n{unstaged}\nstaged:\n{staged}")
        }
    };
    Ok(Some(output))
}

/// [`hardened_git_bytes`], whose output must be text.
pub(crate) fn hardened_git(worktree: &str, args: &[&str]) -> Result<String> {
    String::from_utf8(hardened_git_bytes(worktree, args)?).map_err(|error| {
        Error::provider_classified(
            "evidence",
            format!("Git output was not UTF-8: {error}"),
            crate::ProviderErrorKind::Protocol,
        )
    })
}

/// Run one fixed Git operation in `worktree`, reading no configuration that could
/// make it run a program or write, and return what it printed.
pub(crate) fn hardened_git_bytes(worktree: &str, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    let path = std::env::var_os("PATH");
    let system_root = std::env::var_os("SystemRoot");
    command.env_clear();
    if let Some(path) = path {
        command.env("PATH", path);
    }
    if let Some(system_root) = system_root {
        command.env("SystemRoot", system_root);
    }
    let output = command
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .args([
            "-c",
            "core.pager=cat",
            "-c",
            "interactive.diffFilter=",
            "-c",
            "diff.external=",
            "-c",
            "core.fsmonitor=false",
        ])
        .arg("-C")
        .arg(worktree)
        .args(args)
        .output()
        .map_err(|error| {
            Error::provider_classified(
                "evidence",
                format!("could not run fixed Git operation: {error}"),
                crate::ProviderErrorKind::Protocol,
            )
        })?;
    if !output.status.success() {
        return Err(Error::provider_classified(
            "evidence",
            format!(
                "fixed Git operation failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            crate::ProviderErrorKind::Protocol,
        ));
    }
    Ok(output.stdout)
}

/// The evidence contract every evaluator is handed, the same in every mode. It
/// says only what counts as evidence and how to gather it; what the judge may do
/// to the tree is its oneharness mode's to enforce, never this prompt's to state.
fn evidence_prompt(context: EvidenceContext<'_>, images: Option<&JudgeImages>) -> String {
    let worktree = context.worktree.unwrap_or("(not supplied)");
    let histories = if context.history_files.is_empty() {
        "  (none supplied)".to_string()
    } else {
        context
            .history_files
            .iter()
            .map(|p| format!("  - {p}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "{EVIDENCE_PROMPT_MARKER}\n\
         `[tool]` lines are abbreviated summaries; absence there is not evidence of absence. \
         Inspect files, git state, and full history, and verify the work yourself — for example \
         by reading the commit log or running the tests. Before the final answer you may request \
         exactly `{{\"tool\":\"git_status\"}}` or `{{\"tool\":\"git_diff\"}}`; no other member is allowed.\n\
         Worktree: {worktree}\nHistory files (exact producer-returned paths):\n{histories}\n\n{artifacts}{omitted}{skills}",
        artifacts = artifacts_prompt(&context, images),
        omitted = omitted_images_prompt(images),
        skills = required_skills_prompt(context.required_skills),
    )
}

/// The heading of the section every judge-side prompt lists the conversation's
/// required skills under, and what the completion criterion's clause refers to.
pub const REQUIRED_SKILLS_PROMPT_MARKER: &str = "REQUIRED SKILLS";

/// The clause a conversation's required skills add to its completion criterion.
pub const REQUIRED_SKILLS_CRITERION: &str = "The worker followed each required skill listed \
under REQUIRED SKILLS wherever its instructions apply to the work it did.";

/// What every judge is told about the skills listed to it: an `oneharness` judge
/// in its prompt's section, a `command` judge in its frame's `required_skills`.
pub const REQUIRED_SKILLS_INSTRUCTION: &str =
    "The worker was required to use each repository skill below for this work, and \
     oneharness delivered each one into the worker's context. Read each `SKILL.md` before \
     ruling, and hold the worker to its instructions wherever they apply to the work it did.";

/// The section naming the conversation's required skills. Empty when there are
/// none, which keeps every prompt's bytes what they were before required skills
/// existed.
fn required_skills_prompt(skills: &[crate::RequiredSkill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut section = format!("{REQUIRED_SKILLS_PROMPT_MARKER}\n{REQUIRED_SKILLS_INSTRUCTION}\n");
    for skill in skills {
        let deliveries = if skill.deliveries.is_empty() {
            "(no worker turn has run)".to_string()
        } else {
            skill
                .deliveries
                .iter()
                .map(|d| format!("turn {} ({})", d.turn, d.delivery))
                .collect::<Vec<_>>()
                .join(", ")
        };
        section.push_str(&format!(
            "  - {name}\n    SKILL.md: {path}\n    sha256: {sha}\n    Delivered to the worker: {deliveries}\n",
            name = skill.name,
            path = skill.skill_md,
            sha = skill.sha256,
        ));
    }
    section.push('\n');
    section
}

/// The section naming each change-set image the turn could not carry, so the
/// judge can say what it was not shown. Empty when every one is attached.
fn omitted_images_prompt(images: Option<&JudgeImages>) -> String {
    let Some(images) = images.filter(|images| !images.omitted.is_empty()) else {
        return String::new();
    };
    let mut section = String::from(
        "IMAGES NOT ATTACHED\n\
         The change under evaluation also adds or modifies these images, which this turn could \
         not carry. You have not been shown them: say so wherever your judgement depends on one.\n",
    );
    for path in &images.omitted {
        section.push_str(&format!("  - {path} (not attached)\n"));
    }
    section.push('\n');
    section
}

/// The most files listed beneath one named artifact directory.
pub const ARTIFACT_LISTING_LIMIT: usize = 50;

/// The section naming the caller's artifacts, read from the filesystem as the
/// prompt is built — so every judge-side turn sees the tree as it is then. Empty
/// when none are named, which keeps every prompt's bytes what they were before
/// artifacts existed.
fn artifacts_prompt(context: &EvidenceContext<'_>, images: Option<&JudgeImages>) -> String {
    if context.artifacts.is_empty() {
        return String::new();
    }
    let mut section = String::from(
        "ARTIFACTS TO READ DIRECTLY\n\
         The caller named these artifacts as work under evaluation. They may be untracked or \
         gitignored, so `git_status` and `git_diff` do not show them: read them directly.\n",
    );
    for resolved in context.resolved_artifacts() {
        let path = std::path::Path::new(&resolved);
        match std::fs::metadata(path) {
            Err(_) => section.push_str(&format!("  - {resolved} (does not exist)\n")),
            Ok(meta) if meta.is_dir() => {
                let mut files = Vec::new();
                collect_files(path, &mut files);
                // Newest first; the path breaks a tie so the listing is stable.
                files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                section.push_str(&format!(
                    "  - {resolved} (directory; its files, newest-modified first):\n"
                ));
                for (file, _) in files.iter().take(ARTIFACT_LISTING_LIMIT) {
                    section.push_str(&format!("    - {}\n", file.display()));
                }
                if files.is_empty() {
                    section.push_str("    (no files)\n");
                }
                if let Some(omitted) = files.len().checked_sub(ARTIFACT_LISTING_LIMIT) {
                    if omitted > 0 {
                        section.push_str(&format!(
                            "    ({omitted} older files omitted; read the directory to see them)\n"
                        ));
                    }
                }
            }
            Ok(_) => match images.and_then(|images| images.attached_as(path)) {
                Some(attached) => section.push_str(&format!(
                    "  - {} (attached as an image labelled with this path)\n",
                    attached.display()
                )),
                None => section.push_str(&format!("  - {resolved}\n")),
            },
        }
    }
    section.push('\n');
    section
}

/// Every file beneath `dir` with its modification time. A symlinked directory is
/// not descended into, so a link cycle cannot loop, and an entry that cannot be
/// read is skipped rather than failing the judge-side turn it is listed for.
fn collect_files(
    dir: &std::path::Path,
    files: &mut Vec<(std::path::PathBuf, std::time::SystemTime)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_files(&path, files);
        } else if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                files.push((path, modified));
            }
        }
    }
}

/// The most recent user message — the next-turn prompt when continuing a session.
#[must_use]
pub fn latest_user_message(messages: &[Message]) -> Option<&str> {
    messages
        .iter()
        .rev()
        .find(|m| m.role == crate::transcript::Role::User)
        .map(|m| m.content.as_str())
}

/// The `respond` prompt: just the latest user turn when `continuing` a real
/// harness session (the session already carries the earlier turns), or the whole
/// inlined transcript otherwise. One rule for "continue vs. re-inline", shared by
/// every provider that drives a real model.
#[must_use]
pub fn latest_or_inline(messages: &[Message], continuing: bool) -> String {
    if continuing {
        latest_user_message(messages)
            .map(str::to_string)
            .unwrap_or_default()
    } else {
        build_respond_prompt(messages)
    }
}

/// Extract the first JSON object from text (used only by the legacy supervisor).
fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

/// Parse only the final non-empty answer-text line as a typed [`JudgeVerdict`].
///
/// # Errors
/// [`Error::Provider`](crate::Error::Provider) (classified
/// [`Protocol`](crate::ProviderErrorKind::Protocol)) if no JSON object is present,
/// it is not valid JSON, `value` is missing, or `value` has the wrong type.
pub fn parse_verdict(kind: JudgeKind, context: &str, text: &str) -> Result<JudgeVerdict> {
    use crate::error::ProviderErrorKind::Protocol;

    let json = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .ok_or_else(|| {
            Error::provider_classified(
                context,
                "judge returned no non-empty answer-text line",
                Protocol,
            )
        })?;
    #[derive(Deserialize)]
    struct VerdictLine {
        value: serde_json::Value,
        #[serde(default)]
        reason: String,
    }
    let value: VerdictLine = serde_json::from_str(json).map_err(|e| {
        Error::provider_classified(
            context,
            format!("judge verdict was not valid JSON: {e}; got: {json}"),
            Protocol,
        )
    })?;
    let reason = value.reason;
    let raw = &value.value;

    let verdict_value = match kind {
        JudgeKind::Boolean => JudgeValue::Bool(raw.as_bool().ok_or_else(|| {
            Error::provider_classified(
                context,
                format!("boolean judge `value` was not a bool: {raw}"),
                Protocol,
            )
        })?),
        JudgeKind::Numeric => JudgeValue::Number(raw.as_f64().ok_or_else(|| {
            Error::provider_classified(
                context,
                format!("numeric judge `value` was not a number: {raw}"),
                Protocol,
            )
        })?),
    };

    Ok(JudgeVerdict {
        value: verdict_value,
        reason,
        usage: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ProviderErrorKind;
    use crate::transcript::{ToolEvent, Transcript};
    use serde_json::json;

    #[derive(Default)]
    struct DefaultSupervisor {
        complete: bool,
        /// The simulated user has nothing to say — the legacy shape of the same
        /// defect, since a blank next turn is as useless to the worker as none.
        blank_user: bool,
    }

    impl Provider for DefaultSupervisor {
        fn respond(
            &self,
            _: &SkillRef<'_>,
            _: &[Message],
            _: Option<&str>,
        ) -> Result<AssistantTurn> {
            unreachable!()
        }
        fn simulate_user(&self, _: &str, _: &[Message], _: Option<&str>) -> Result<UserTurn> {
            Ok(UserTurn {
                message: if self.blank_user {
                    "  ".into()
                } else {
                    "next".into()
                },
                stop: false,
                usage: Some(Usage {
                    output_tokens: Some(2),
                    ..Usage::default()
                }),
            })
        }
        fn judge(&self, _: &JudgeQuery<'_>, _: &[Message]) -> Result<JudgeVerdict> {
            Ok(JudgeVerdict {
                value: JudgeValue::Bool(self.complete),
                reason: "because".into(),
                usage: None,
            })
        }
        fn assess(&self, _: &str, _: &[Message]) -> Result<Assessment> {
            unreachable!()
        }
    }

    fn transcript_with_event() -> Transcript {
        let mut t = Transcript::from_input("commit the change");
        t.push(Message::assistant("done").with_events(vec![ToolEvent {
            kind: "tool_call".into(),
            name: Some("bash".into()),
            input: Some(json!({"command": "git commit -m x"})),
            output: Some("SECRET_RAW_TOOL_DUMP".into()),
            index: 0,
            tool_call_id: None,
        }]));
        t
    }

    #[test]
    fn judge_prompt_includes_tool_events() {
        let t = transcript_with_event();
        let prompt = build_judge_prompt(
            &JudgeQuery {
                kind: JudgeKind::Boolean,
                criterion: "the change was committed",
                scale: None,
            },
            &t.messages,
        );
        assert!(prompt.contains("[tool]"));
        assert!(prompt.contains("git commit"));
        assert!(prompt.contains("the change was committed"));
        // The transcript must precede the criterion so the framing+transcript
        // prefix is shared (and prompt-cacheable) across criteria.
        let transcript_at = prompt.find("Transcript").unwrap();
        let criterion_at = prompt.find("Criterion:").unwrap();
        assert!(
            transcript_at < criterion_at,
            "transcript must come before the criterion for prefix caching"
        );
    }

    #[test]
    fn user_and_respond_prompts_omit_events() {
        let t = transcript_with_event();
        assert!(!build_user_prompt("a shopper", &t.messages).contains("[tool]"));
        assert!(!build_respond_prompt(&t.messages).contains("[tool]"));
    }

    #[test]
    fn numeric_prompt_carries_scale() {
        let prompt = build_judge_prompt(
            &JudgeQuery {
                kind: JudgeKind::Numeric,
                criterion: "politeness",
                scale: Some((1.0, 5.0)),
            },
            &[],
        );
        assert!(prompt.contains("scale from 1 to 5"));
    }

    #[test]
    fn assessment_prompt_includes_tool_events_and_request() {
        let prompt =
            build_assessment_prompt("identify follow-up work", &transcript_with_event().messages);
        assert!(prompt.contains("[tool]"));
        assert!(prompt.contains("git commit"));
        assert!(prompt.contains("identify follow-up work"));
    }

    #[test]
    fn every_evaluator_prompt_carries_the_same_exact_evidence_contract() {
        let histories = vec![
            "/absolute/agent-a.jsonl".into(),
            "/absolute/agent-b.jsonl".into(),
        ];
        let evidence = EvidenceContext {
            worktree: Some("/worktree"),
            history_files: &histories,
            artifacts: &[],
            required_skills: &[],
        };
        let messages = transcript_with_event();
        let boolean = build_judge_prompt_with_evidence(
            &JudgeQuery {
                kind: JudgeKind::Boolean,
                criterion: "done",
                scale: None,
            },
            &messages.messages,
            evidence,
        );
        let numeric = build_judge_prompt_with_evidence(
            &JudgeQuery {
                kind: JudgeKind::Numeric,
                criterion: "quality",
                scale: Some((1.0, 5.0)),
            },
            &messages.messages,
            evidence,
        );
        let supervisor = build_supervisor_prompt_with_evidence(
            &SupervisorQuery {
                task: "task",
                persona: "reviewer",
                done_when: None,
                worktree: "/worktree",
                history_name: "unused",
                notes: &[],
                turn: TurnOutcome::Taken,
                turn_index: 1,
            },
            &messages.messages,
            evidence,
        );
        let assessment =
            build_assessment_prompt_with_evidence("follow-ups", &messages.messages, evidence);
        for prompt in [&boolean, &numeric, &supervisor, &assessment] {
            for expected in [
                EVIDENCE_PROMPT_MARKER,
                "absence there is not evidence of absence",
                "Inspect files, git state, and full history",
                "verify the work yourself",
                "Worktree: /worktree",
                "/absolute/agent-a.jsonl",
                "/absolute/agent-b.jsonl",
            ] {
                assert!(
                    prompt.contains(expected),
                    "missing `{expected}` in {prompt}"
                );
            }
        }
        for prompt in [&boolean, &numeric] {
            assert!(
                prompt.contains("final non-empty answer-text line must be exactly one JSON object")
            );
            assert!(prompt.contains("Tool transport events may occur before answer text"));
        }
    }

    #[test]
    fn supervisor_prompt_carries_contract_context_and_only_compact_events() {
        let prompt = build_supervisor_prompt(
            &SupervisorQuery {
                task: "ship the fix",
                persona: "a strict reviewer",
                done_when: Some("tests pass"),
                worktree: "/repo",
                history_name: "run-skill",
                notes: &[],
                turn: TurnOutcome::Taken,
                turn_index: 1,
            },
            &transcript_with_event().messages,
        );
        for expected in [
            "ship the fix",
            "a strict reviewer",
            "tests pass",
            "[tool]",
            "git commit",
            EVIDENCE_PROMPT_MARKER,
            "Worktree: /repo",
        ] {
            assert!(prompt.contains(expected), "missing {expected}");
        }
        assert!(!prompt.contains("SECRET_RAW_TOOL_DUMP"));
    }

    #[test]
    fn supervisor_prompt_states_what_message_is_for_and_that_it_is_required() {
        // The whole defect starts here: a supervisor that is never told what
        // `message` does has no reason to write one, and "not done" with nothing
        // in it leaves the worker — which receives that string and nothing else —
        // with no path forward.
        let prompt = build_supervisor_prompt(
            &SupervisorQuery {
                task: "ship the fix",
                persona: "a strict reviewer",
                done_when: None,
                worktree: "/repo",
                history_name: "run-skill",
                notes: &[],
                turn: TurnOutcome::Taken,
                turn_index: 1,
            },
            &[],
        );
        for expected in [
            "handed to the agent VERBATIM as its next user turn",
            "the only thing the agent receives",
            "concrete next action",
            "not a valid answer",
            "answer `completion:true` with the reason instead",
        ] {
            assert!(prompt.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn supervisor_parser_enforces_discriminated_shapes() {
        assert!(matches!(
            parse_supervisor("{\"completion\":true,\"reason\":\"done\"}"),
            SupervisorOutcome::Completed { .. }
        ));
        assert!(matches!(
            parse_supervisor("{\"completion\":false,\"message\":\"retry\"}"),
            SupervisorOutcome::Continue { .. }
        ));
    }

    #[test]
    fn an_answer_in_neither_shape_is_reported_not_raised() {
        // It used to be a `Protocol` error on the first occurrence, which failed a
        // member whose work was finished and committed — under a word that claims
        // the transport was broken, when the harness had delivered the turn. It is
        // now an outcome the re-ask loop can act on, carrying what was wrong and
        // the answer itself, verbatim: a paragraph in place of an object may have
        // argued a real point, and the settle reason is where it is finally read.
        for (bad, problem) in [
            (
                "I'm checking the committed tree against the amended scope…",
                "not a JSON object",
            ),
            ("{bad json}", "not valid JSON"),
            ("{}", "needs boolean `completion`"),
            ("{\"completion\":\"yes\"}", "needs boolean `completion`"),
            (
                "{\"completion\":true}",
                "requires non-empty `reason` and forbids `message`",
            ),
            (
                "{\"completion\":true,\"reason\":\"done\",\"message\":\"x\"}",
                "requires non-empty `reason` and forbids `message`",
            ),
        ] {
            match parse_supervisor(bad) {
                SupervisorOutcome::Unparseable {
                    problem: got,
                    answer,
                } => {
                    assert!(got.contains(problem), "{bad}: {got}");
                    assert_eq!(answer, bad, "the answer is carried verbatim");
                }
                other => panic!("{bad} should parse to Unparseable, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_continue_with_nothing_to_say_is_reported_not_raised() {
        // It used to be a `Protocol` error, which aborted the run and destroyed
        // every turn of work behind it. It is now a decision the caller can act on
        // — and the blank message is still never handed on as a user turn.
        for empty in [
            "{\"completion\":false}",
            "{\"completion\":false,\"message\":\"\"}",
            "{\"completion\":false,\"message\":\"   \",\"reason\":\"still failing\"}",
        ] {
            assert!(
                matches!(
                    parse_supervisor(empty),
                    SupervisorOutcome::NoInstruction { .. }
                ),
                "{empty} should parse to NoInstruction"
            );
        }
        assert!(
            matches!(
                parse_supervisor("{\"completion\":false,\"reason\":\"still failing\"}"),
                SupervisorOutcome::NoInstruction { reason } if reason == "still failing"
            ),
            "the supervisor's own reason is carried through"
        );
    }

    /// A supervisor whose first `unusable` attempts are answered by `first`, then
    /// a usable continue.
    fn unusable_then_continue(
        unusable: u32,
        first: impl Fn() -> SupervisorOutcome,
    ) -> impl FnMut(Ask) -> Result<SupervisorTurn> {
        move |ask| {
            let outcome = if ask.attempt < unusable {
                first()
            } else {
                SupervisorOutcome::Continue {
                    message: "run the integration suite".into(),
                    reason: "unit tests alone are insufficient".into(),
                }
            };
            Ok(SupervisorTurn {
                outcome,
                usage: Some(Usage {
                    output_tokens: Some(1),
                    ..Usage::default()
                }),
            })
        }
    }

    fn blank() -> SupervisorOutcome {
        SupervisorOutcome::NoInstruction {
            reason: "not yet".into(),
        }
    }

    fn prose() -> SupervisorOutcome {
        SupervisorOutcome::Unparseable {
            problem: "not a JSON object".into(),
            answer: "I'm checking the committed tree…".into(),
        }
    }

    #[test]
    fn a_supervisor_with_nothing_to_say_is_asked_again() {
        let mut asks = Vec::new();
        let mut ask = unusable_then_continue(SUPERVISOR_REASK_LIMIT, blank);
        let turn = supervise_with_reask(|a| {
            asks.push(a);
            ask(a)
        })
        .unwrap();
        assert!(matches!(
            turn.outcome,
            SupervisorOutcome::Continue { ref message, .. } if message == "run the integration suite"
        ));
        // Every attempt is a real judge-side call, so every attempt is billed.
        assert_eq!(
            turn.usage.unwrap().output_tokens,
            Some(u64::from(SUPERVISOR_REASK_LIMIT) + 1)
        );
        // The first ask carries no correction; every re-ask names what was unusable.
        assert_eq!(asks[0].reask, None);
        assert_eq!(asks[0].note(), "");
        for re in &asks[1..] {
            assert_eq!(re.reask, Some(Reask::NoInstruction));
            assert_eq!(re.note(), SUPERVISOR_REASK_NOTE);
        }
    }

    #[test]
    fn a_supervisor_whose_answer_does_not_parse_is_asked_again() {
        // The same widening for the answer that used to be fatal on sight: the
        // re-ask carries the note naming the shape, and the usable answer that
        // follows is the decision, billed for every attempt it took.
        let mut asks = Vec::new();
        let mut ask = unusable_then_continue(SUPERVISOR_REASK_LIMIT, prose);
        let turn = supervise_with_reask(|a| {
            asks.push(a);
            ask(a)
        })
        .unwrap();
        assert!(matches!(
            turn.outcome,
            SupervisorOutcome::Continue { ref message, .. } if message == "run the integration suite"
        ));
        assert_eq!(
            turn.usage.unwrap().output_tokens,
            Some(u64::from(SUPERVISOR_REASK_LIMIT) + 1)
        );
        assert_eq!(asks[0].reask, None);
        for re in &asks[1..] {
            assert_eq!(re.reask, Some(Reask::Unparseable));
            assert_eq!(re.note(), SUPERVISOR_UNPARSED_NOTE);
        }
    }

    #[test]
    fn a_supervisor_that_never_says_anything_settles_instead_of_erroring() {
        let mut attempts = 0;
        let turn = supervise_with_reask(|_| {
            attempts += 1;
            Ok(SupervisorTurn {
                outcome: SupervisorOutcome::NoInstruction {
                    reason: "nothing to add".into(),
                },
                usage: None,
            })
        })
        .unwrap();
        assert_eq!(
            attempts,
            SUPERVISOR_REASK_LIMIT + 1,
            "the bound is honoured"
        );
        assert!(matches!(
            turn.outcome,
            SupervisorOutcome::NoInstruction { reason } if reason == "nothing to add"
        ));
    }

    #[test]
    fn a_supervisor_that_never_parses_settles_instead_of_erroring() {
        // Bounded, and the ending is the last unparseable answer itself — not an
        // error, so a consumer tells it from a transport failure, and not
        // `NoInstruction`, so it tells it from a supervisor with nothing to say.
        let mut attempts = 0;
        let turn = supervise_with_reask(|_| {
            attempts += 1;
            Ok(SupervisorTurn {
                outcome: prose(),
                usage: None,
            })
        })
        .unwrap();
        assert_eq!(
            attempts,
            SUPERVISOR_REASK_LIMIT + 1,
            "the bound is honoured"
        );
        assert_eq!(turn.outcome, prose());
    }

    #[test]
    fn one_bound_covers_a_mix_of_unusable_answers() {
        // The re-asks are one budget for one decision, and each re-ask says what
        // was wrong with the answer just before it, not the first one.
        let mut asks = Vec::new();
        let turn = supervise_with_reask(|a| {
            asks.push(a);
            Ok(SupervisorTurn {
                outcome: if a.attempt == 0 { prose() } else { blank() },
                usage: None,
            })
        })
        .unwrap();
        assert_eq!(asks.len() as u32, SUPERVISOR_REASK_LIMIT + 1);
        assert_eq!(asks[1].reask, Some(Reask::Unparseable));
        assert_eq!(asks[2].reask, Some(Reask::NoInstruction));
        assert_eq!(
            turn.outcome,
            blank(),
            "the last unusable answer is the ending"
        );
    }

    #[test]
    fn a_failing_supervisor_call_is_still_fatal() {
        // The re-ask is for a supervisor with nothing to say, not for a broken
        // transport: retrying that would only multiply the failure.
        let mut attempts = 0;
        let err = supervise_with_reask(|_| {
            attempts += 1;
            Err(Error::provider_classified(
                "c",
                "the judge exited non-zero",
                ProviderErrorKind::Protocol,
            ))
        })
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
    }

    #[test]
    fn provider_default_supervisor_preserves_legacy_implementors() {
        let query = SupervisorQuery {
            task: "task",
            persona: "persona",
            done_when: None,
            worktree: "/repo",
            history_name: "run",
            notes: &[],
            turn: TurnOutcome::Taken,
            turn_index: 1,
        };
        let completed = DefaultSupervisor {
            complete: true,
            ..DefaultSupervisor::default()
        }
        .supervise(&query, &[], Some("user"))
        .unwrap();
        assert!(
            matches!(completed.outcome, SupervisorOutcome::Completed { reason } if reason == "because")
        );
        let continued = DefaultSupervisor::default()
            .supervise(&query, &[], Some("user"))
            .unwrap();
        assert!(
            matches!(continued.outcome, SupervisorOutcome::Continue { message, reason } if message == "next" && reason == "because")
        );
        assert_eq!(continued.usage.unwrap().output_tokens, Some(2));
    }

    #[test]
    fn the_default_supervisor_never_hands_on_a_blank_next_turn() {
        let query = SupervisorQuery {
            task: "task",
            persona: "persona",
            done_when: None,
            worktree: "/repo",
            history_name: "run",
            notes: &[],
            turn: TurnOutcome::Taken,
            turn_index: 1,
        };
        let turn = DefaultSupervisor {
            complete: false,
            blank_user: true,
        }
        .supervise(&query, &[], Some("user"))
        .unwrap();
        assert!(
            matches!(turn.outcome, SupervisorOutcome::NoInstruction { .. }),
            "a whitespace-only simulated user turn is no instruction at all"
        );
    }

    #[test]
    fn latest_user_message_finds_last_user_turn() {
        let mut t = Transcript::from_input("first");
        t.push(Message::assistant("reply"));
        t.push(Message::user("second"));
        assert_eq!(latest_user_message(&t.messages), Some("second"));
        assert_eq!(latest_user_message(&[]), None);
    }

    #[test]
    fn parse_verdict_uses_only_the_final_non_empty_line() {
        let v = parse_verdict(
            JudgeKind::Boolean,
            "test:judge",
            "Earlier prose and {\"value\":false}.\n{\"value\": true, \"reason\": \"ok\"}\n\n",
        )
        .unwrap();
        assert_eq!(v.value, JudgeValue::Bool(true));
        assert_eq!(v.reason, "ok");
        for text in [
            "{\"value\":true}\ntrailing prose",
            "```json\n{\"value\":true}\n```",
            "{\"value\":true} trailing",
            "\n \n",
        ] {
            assert_eq!(
                parse_verdict(JudgeKind::Boolean, "c", text)
                    .unwrap_err()
                    .kind(),
                Some(ProviderErrorKind::Protocol)
            );
        }
    }

    #[test]
    fn parse_verdict_numeric() {
        let v = parse_verdict(JudgeKind::Numeric, "c", "{\"value\": 7.5}").unwrap();
        assert_eq!(v.value, JudgeValue::Number(7.5));
        assert_eq!(v.reason, "");
    }

    #[test]
    fn no_named_artifacts_leave_the_evidence_contract_exactly_this() {
        let histories = vec!["/h.jsonl".to_string()];
        let prompt = evidence_prompt(
            EvidenceContext {
                worktree: Some("/w"),
                history_files: &histories,
                artifacts: &[],
                required_skills: &[],
            },
            None,
        );
        assert_eq!(
            prompt,
            format!(
                "{EVIDENCE_PROMPT_MARKER}\n`[tool]` lines are abbreviated summaries; absence there \
                 is not evidence of absence. Inspect files, git state, and full history, and verify \
                 the work yourself — for example by reading the commit log or running the tests. \
                 Before the final answer you may request exactly `{{\"tool\":\"git_status\"}}` or \
                 `{{\"tool\":\"git_diff\"}}`; no other member is allowed.\nWorktree: /w\nHistory \
                 files (exact producer-returned paths):\n  - /h.jsonl\n\n"
            )
        );
        assert_eq!(EVIDENCE_PROMPT_MARKER, "EVIDENCE CONTRACT");
    }

    #[test]
    fn every_evaluator_prompt_lists_the_required_skills_and_none_leave_it_byte_identical() {
        let transcript = transcript_with_event();
        let messages = &transcript.messages;
        let skills = [
            crate::RequiredSkill {
                name: "run-e2e".into(),
                skill_md: "/w/.agents/skills/run-e2e/SKILL.md".into(),
                sha256: "a".repeat(64),
                deliveries: vec![
                    crate::SkillTurnDelivery {
                        turn: 1,
                        delivery: "system".into(),
                    },
                    crate::SkillTurnDelivery {
                        turn: 2,
                        delivery: "session".into(),
                    },
                ],
            },
            crate::RequiredSkill {
                name: "migrate".into(),
                skill_md: "/w/.claude/skills/migrate/SKILL.md".into(),
                sha256: "b".repeat(64),
                deliveries: Vec::new(),
            },
        ];
        let none = EvidenceContext {
            worktree: Some("/w"),
            history_files: &[],
            artifacts: &[],
            required_skills: &[],
        };
        let required = EvidenceContext {
            required_skills: &skills,
            ..none
        };
        let query = JudgeQuery {
            kind: JudgeKind::Boolean,
            criterion: "it committed",
            scale: None,
        };
        let numeric = JudgeQuery {
            kind: JudgeKind::Numeric,
            criterion: "it committed",
            scale: Some((0.0, 10.0)),
        };
        let supervisor = SupervisorQuery {
            task: "commit",
            persona: "reviewer",
            done_when: None,
            worktree: "/w",
            history_name: "h",
            notes: &[],
            turn: TurnOutcome::Taken,
            turn_index: 1,
        };
        let section = format!(
            "{REQUIRED_SKILLS_PROMPT_MARKER}\n\
             The worker was required to use each repository skill below for this work, and \
             oneharness delivered each one into the worker's context. Read each `SKILL.md` \
             before ruling, and hold the worker to its instructions wherever they apply to the \
             work it did.\n  \
             - run-e2e\n    SKILL.md: /w/.agents/skills/run-e2e/SKILL.md\n    sha256: {a}\n    \
             Delivered to the worker: turn 1 (system), turn 2 (session)\n  \
             - migrate\n    SKILL.md: /w/.claude/skills/migrate/SKILL.md\n    sha256: {b}\n    \
             Delivered to the worker: (no worker turn has run)\n\n",
            a = "a".repeat(64),
            b = "b".repeat(64),
        );
        // The section is the only thing required skills add: removing it leaves
        // exactly the prompt a conversation naming none is sent.
        for (with, without) in [
            (
                build_judge_prompt_with_evidence(&query, messages, required),
                build_judge_prompt_with_evidence(&query, messages, none),
            ),
            (
                build_judge_prompt_with_evidence(&numeric, messages, required),
                build_judge_prompt_with_evidence(&numeric, messages, none),
            ),
            (
                build_supervisor_prompt_with_evidence(&supervisor, messages, required),
                build_supervisor_prompt_with_evidence(&supervisor, messages, none),
            ),
            (
                build_assessment_prompt_with_evidence("left?", messages, required),
                build_assessment_prompt_with_evidence("left?", messages, none),
            ),
        ] {
            assert_eq!(with.matches(&section).count(), 1, "{with}");
            assert_eq!(with.replace(&section, ""), without);
            assert!(
                !without.contains(REQUIRED_SKILLS_PROMPT_MARKER),
                "{without}"
            );
        }
    }

    #[test]
    fn a_judges_framing_reaches_every_evaluator_prompt_and_the_default_changes_none() {
        let transcript = transcript_with_event();
        let messages = &transcript.messages;
        let evidence = EvidenceContext {
            worktree: Some("/w"),
            history_files: &[],
            artifacts: &[],
            required_skills: &[],
        };
        let query = JudgeQuery {
            kind: JudgeKind::Boolean,
            criterion: "it committed",
            scale: None,
        };
        let supervisor = SupervisorQuery {
            task: "commit",
            persona: "reviewer",
            done_when: None,
            worktree: "/w",
            history_name: "h",
            notes: &[],
            turn: TurnOutcome::Taken,
            turn_index: 1,
        };
        // The default framing is exactly the public builders' output.
        assert_eq!(
            judge_prompt(&query, messages, evidence, JudgeFraming::default()),
            build_judge_prompt_with_evidence(&query, messages, evidence)
        );
        assert_eq!(
            supervisor_prompt(&supervisor, messages, evidence, JudgeFraming::default()),
            build_supervisor_prompt_with_evidence(&supervisor, messages, evidence)
        );
        assert_eq!(
            assessment_prompt("left?", messages, evidence, JudgeFraming::default()),
            build_assessment_prompt_with_evidence("left?", messages, evidence)
        );
        let framing = JudgeFraming {
            instructions: Some("  Run the tests.  "),
            images: None,
        };
        let suffix = "\n\nInstructions for this judge:\nRun the tests.";
        for prompt in [
            judge_prompt(&query, messages, evidence, framing),
            supervisor_prompt(&supervisor, messages, evidence, framing),
            assessment_prompt("left?", messages, evidence, framing),
        ] {
            assert!(prompt.ends_with(suffix), "{prompt}");
            assert!(prompt.contains(EVIDENCE_PROMPT_MARKER), "{prompt}");
        }
        // Blank instructions append nothing.
        let blank = JudgeFraming {
            instructions: Some("   "),
            images: None,
        };
        assert_eq!(
            judge_prompt(&query, messages, evidence, blank),
            build_judge_prompt_with_evidence(&query, messages, evidence)
        );
    }

    #[test]
    fn the_evidence_tool_retry_limit_is_unchanged() {
        assert_eq!(EVIDENCE_TOOL_RETRY_LIMIT, 4);
    }

    #[test]
    fn named_artifacts_are_resolved_listed_newest_first_and_bounded() {
        use std::fs;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("onejudge-artifacts-{}-{nonce}", std::process::id()));
        let plans = root.join(".plans");
        fs::create_dir_all(plans.join("nested")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        let base = SystemTime::now() - Duration::from_secs(3600);
        let total = ARTIFACT_LISTING_LIMIT + 2;
        for i in 0..total {
            // The newest file sits one directory down, so the listing is recursive.
            let path = if i == total - 1 {
                plans.join("nested").join(format!("plan-{i:02}.md"))
            } else {
                plans.join(format!("plan-{i:02}.md"))
            };
            fs::write(&path, "plan\n").unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(base + Duration::from_secs(i as u64))
                .unwrap();
        }
        fs::write(root.join("design.md"), "design\n").unwrap();
        let design = root.join("design.md").display().to_string();
        let named = vec![
            design.clone(),
            ".plans".to_string(),
            "absent.md".to_string(),
            "empty".to_string(),
        ];
        let worktree = root.display().to_string();
        let prompt = evidence_prompt(
            EvidenceContext {
                worktree: Some(&worktree),
                history_files: &[],
                artifacts: &named,
                required_skills: &[],
            },
            None,
        );

        let section = prompt
            .split_once("ARTIFACTS TO READ DIRECTLY\n")
            .expect("a named artifact adds the section after the contract")
            .1;
        assert!(section.contains(
            "They may be untracked or gitignored, so `git_status` and `git_diff` do not show \
             them: read them directly."
        ));
        assert!(section.contains(&format!("  - {design}\n")));
        assert!(section.contains(&format!(
            "  - {} (does not exist)\n",
            root.join("absent.md").display()
        )));
        assert!(section.contains(&format!(
            "  - {} (directory; its files, newest-modified first):\n    (no files)\n",
            root.join("empty").display()
        )));
        let listed: Vec<&str> = section
            .split_once(&format!(
                "  - {} (directory; its files, newest-modified first):\n",
                plans.display()
            ))
            .unwrap()
            .1
            .lines()
            .map_while(|line| line.strip_prefix("    - "))
            .collect();
        let mut expected = vec![plans
            .join("nested")
            .join(format!("plan-{:02}.md", total - 1))
            .display()
            .to_string()];
        expected.extend(
            (2..total - 1)
                .rev()
                .map(|i| plans.join(format!("plan-{i:02}.md")).display().to_string()),
        );
        assert_eq!(listed, expected);
        assert!(section.contains("    (2 older files omitted; read the directory to see them)\n"));
        assert!(prompt.ends_with("\n\n"));
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn a_listing_never_follows_a_directory_link_and_skips_what_it_cannot_read() {
        use std::fs;
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "onejudge-artifact-links-{}-{nonce}",
            std::process::id()
        ));
        let plans = root.join(".plans");
        fs::create_dir_all(plans.join("locked")).unwrap();
        fs::write(plans.join("kept.md"), "kept\n").unwrap();
        fs::write(plans.join("locked").join("hidden.md"), "hidden\n").unwrap();
        // A link back up to the worktree: followed, the walk would never end.
        symlink(&root, plans.join("loop")).unwrap();
        // A link to a file is still a file to read.
        symlink(plans.join("kept.md"), plans.join("alias.md")).unwrap();
        fs::set_permissions(plans.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        // Only a process whose privileges ignore mode bits can still read it.
        let readable = fs::read_dir(plans.join("locked")).is_ok();
        let named = vec![".plans".to_string()];
        let worktree = root.display().to_string();
        let prompt = evidence_prompt(
            EvidenceContext {
                worktree: Some(&worktree),
                history_files: &[],
                artifacts: &named,
                required_skills: &[],
            },
            None,
        );
        fs::set_permissions(plans.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();

        let mut listed: Vec<&str> = prompt
            .lines()
            .filter_map(|line| line.strip_prefix("    - "))
            .collect();
        listed.sort_unstable();
        let mut expected = vec![
            plans.join("alias.md").display().to_string(),
            plans.join("kept.md").display().to_string(),
        ];
        if readable {
            expected.push(plans.join("locked").join("hidden.md").display().to_string());
        }
        expected.sort();
        assert_eq!(listed, expected);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_verdict_rejects_bad_shapes() {
        for text in [
            "no json here",
            "{not valid}",
            "{\"reason\": \"x\"}",
            "{\"value\": \"nope\"}",
            "{\"value\": true, \"reason\": 3}",
        ] {
            let err = parse_verdict(JudgeKind::Boolean, "c", text).unwrap_err();
            assert_eq!(err.kind(), Some(ProviderErrorKind::Protocol));
        }
        // A number where a bool is required, and vice versa.
        assert!(parse_verdict(JudgeKind::Boolean, "c", "{\"value\": 3}").is_err());
        assert!(parse_verdict(JudgeKind::Numeric, "c", "{\"value\": true}").is_err());
    }

    #[test]
    fn closed_git_tools_report_status_and_both_diff_halves() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("onejudge-evidence-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        fs::write(dir.join("tracked"), "base\n").unwrap();
        assert!(git(&["add", "tracked"]).status.success());
        assert!(git(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "-qm",
            "base"
        ])
        .status
        .success());
        fs::write(dir.join("tracked"), "staged\n").unwrap();
        assert!(git(&["add", "tracked"]).status.success());
        fs::write(dir.join("tracked"), "staged\nunstaged\n").unwrap();
        fs::write(dir.join("untracked"), "new\n").unwrap();
        let worktree = dir.to_str().unwrap();
        let evidence = EvidenceContext {
            worktree: Some(worktree),
            history_files: &[],
            artifacts: &[],
            required_skills: &[],
        };
        let status = resolve_evidence_request("{\"tool\":\"git_status\"}", evidence)
            .unwrap()
            .unwrap();
        assert!(status.contains("MM tracked"));
        assert!(status.contains("?? untracked"));
        let diff = resolve_evidence_request("{\"tool\":\"git_diff\"}", evidence)
            .unwrap()
            .unwrap();
        assert!(diff.contains("+staged"));
        assert!(diff.contains("+unstaged"));
        for refused in [
            "{\"tool\":\"git_status\",\"path\":\"..\"}",
            "{\"tool\":\"git_diff\",\"args\":[\"--exec-path\"]}",
            "{\"tool\":\"status\"}",
        ] {
            assert_eq!(
                resolve_evidence_request(refused, evidence)
                    .unwrap_err()
                    .kind(),
                Some(ProviderErrorKind::Protocol)
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closed_git_tools_distinguish_answers_from_refused_requests_and_fail_closed() {
        let no_evidence = EvidenceContext::default();
        for answer in ["ordinary assessment", "{\"value\":true}", "{}"] {
            assert_eq!(resolve_evidence_request(answer, no_evidence).unwrap(), None);
        }

        for request in ["{\"tool\":null}", "{\"tool\":\"git_status\"}"] {
            let error = resolve_evidence_request(request, no_evidence).unwrap_err();
            assert_eq!(error.kind(), Some(ProviderErrorKind::Protocol));
        }

        let missing_worktree = EvidenceContext {
            worktree: Some("/onejudge/evidence/worktree/does-not-exist"),
            history_files: &[],
            artifacts: &[],
            required_skills: &[],
        };
        let error =
            resolve_evidence_request("{\"tool\":\"git_status\"}", missing_worktree).unwrap_err();
        assert_eq!(error.kind(), Some(ProviderErrorKind::Protocol));
        assert!(error.to_string().contains("fixed Git operation failed"));
    }

    #[test]
    fn judge_value_deserializes_untagged() {
        let b: JudgeValue = serde_json::from_str("true").unwrap();
        assert_eq!(b, JudgeValue::Bool(true));
        let n: JudgeValue = serde_json::from_str("4").unwrap();
        assert_eq!(n, JudgeValue::Number(4.0));
    }
}
