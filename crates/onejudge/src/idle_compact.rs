//! Compacting either side of a conversation **while it is idle**.
//!
//! A long-lived conversation grows with every turn on both of its sides, and
//! every later turn pays for the whole context. A harness's own autocompaction
//! fires inside a turn somebody may be waiting on; compacting between turns, once
//! a side is large, costs no turn anything.
//!
//! onejudge's own loop has no idle point — each turn opens as soon as the one
//! before it closes — so onejudge triggers nothing by itself. [`IdleCompaction`]
//! is a handle a **host** calls when it knows the conversation is idle (between a
//! supervisor's close and the next worker turn, from its observation sink; or
//! between two invocations of a conversation continued under one `session`, as
//! `onejudge compact` does). The thresholds it holds each side to are
//! [`IdleCompact`], onejudge configuration (`Settings::idle_compact`, the CLI's
//! `idle_compact:` key).
//!
//! Each side is compacted through exactly the `oneharness` seam, config list,
//! working directory and session name that side's turns run under, so the
//! compaction reaches the same conversation and oneharness rebinds that session
//! name to the compacted fork: the side's next turn resumes it through its
//! session name, as every turn does. The size is read with `oneharness session
//! context`, the compaction made with `oneharness compact` — in process through
//! the linked core, or by spawning the side's named `oneharness` binary (offered
//! to the plan's spawn hook like a turn's process). See `docs/idle-compact.md`.
//!
//! **Call [`IdleCompaction::run`] only while no turn is open on the
//! conversation.** A compaction forks the conversation a turn in flight is still
//! writing to, and the session name is rebound under that turn's feet.

use std::io::Read as _;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oneharness_core::domain::compact::{CompactOutcome, CompactStatus};
use oneharness_core::domain::context::{ContextStatus, SessionContext};
use oneharness_core::domain::sdk::NonEmptyString;
use oneharness_core::io::cancel::CancelToken;
use oneharness_core::io::compact::{compact_session, CompactRequest};
use oneharness_core::io::context::{session_context, ContextRequest};
use oneharness_core::io::run::RunControls;
use serde::{Deserialize, Serialize};

use crate::spawn::{SharedSpawnHook, SpawnContext, Spawner};
use crate::telemetry::TelemetryRole;

/// The per-side token thresholds above which an idle side is compacted.
///
/// Both `None` — the default — compacts nothing, and a conversation configured
/// so behaves exactly as one that never heard of idle compaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct IdleCompact {
    /// Compact the agent side's conversation when its context is above this many tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "agent_above_tokens"
    )]
    pub agent_above_tokens: Option<NonZeroU64>,
    /// Compact each harness-backed supervisor/judge side's conversation above this many tokens.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "supervisor_above_tokens"
    )]
    pub supervisor_above_tokens: Option<NonZeroU64>,
}

/// Read one threshold, refusing zero with a message naming its `key` — serde's
/// own for a `NonZeroU64` names only the type, and a config author needs the key.
fn threshold<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    key: &str,
) -> Result<Option<NonZeroU64>, D::Error> {
    match Option::<u64>::deserialize(deserializer)? {
        None => Ok(None),
        Some(tokens) => NonZeroU64::new(tokens).map(Some).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "`idle_compact.{key}` must be a positive token count, got 0"
            ))
        }),
    }
}

fn agent_above_tokens<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    threshold(deserializer, "agent_above_tokens")
}

fn supervisor_above_tokens<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    threshold(deserializer, "supervisor_above_tokens")
}

/// Which side of the conversation a [`SideCompaction`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CompactionSide {
    /// The worker under evaluation.
    Agent,
    /// A supervisor / judge side — one per harness-backed judge of a panel.
    Supervisor,
}

/// How one side's idle compaction ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum CompactionStatus {
    /// The side was over its threshold and oneharness compacted it; its session
    /// name now continues the compacted fork.
    Compacted,
    /// The side's context was at or under its threshold; nothing was compacted.
    UnderThreshold,
    /// The conversation is resumable but its size could not be read; it is
    /// never compacted blind.
    UnknownSize,
    /// The conversation could not be read at all (no record, not resumable, an
    /// unreadable answer, or a refused `session context`).
    Unread,
    /// The compaction ran and did not complete; the conversation is untouched.
    Failed,
    /// The caller cancelled; the conversation is untouched.
    Cancelled,
    /// The side has no oneharness session to compact (a `command` or `llmlint`
    /// provider, or a plan with no supervisor side).
    Skipped,
}

/// What [`IdleCompaction::run`] did to one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "sdk-schema", derive(schemars::JsonSchema))]
pub struct SideCompaction {
    /// Which side.
    pub side: CompactionSide,
    /// The judge's label, for a supervisor side inside a panel of more than one judge.
    pub judge: Option<String>,
    /// The oneharness session name compacted; `None` only when `skipped`.
    pub session: Option<String>,
    /// The threshold the side was held to; `None` for a `skipped` side.
    pub threshold: Option<u64>,
    /// How it ended.
    pub status: CompactionStatus,
    /// The size `session context` read, when one was read.
    pub context_tokens: Option<u64>,
    /// The compaction's after-count, when a compaction completed and reported one.
    pub context_tokens_after: Option<u64>,
    /// Why, for every status except `compacted` and `under-threshold`.
    pub reason: Option<String>,
}

/// A handle that compacts each configured side of one conversation while it is
/// idle. Built by `cli::Plan::idle_compaction`; owns everything it needs, so it
/// can be moved to another thread while the engine waits in its sink.
#[derive(Clone)]
pub struct IdleCompaction {
    targets: Vec<Target>,
}

impl std::fmt::Debug for IdleCompaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdleCompaction")
            .field("sides", &self.targets.len())
            .finish()
    }
}

impl IdleCompaction {
    #[cfg(any(feature = "cli", test))]
    pub(crate) fn new(targets: Vec<Target>) -> Self {
        Self { targets }
    }

    /// Whether any side has a threshold; `run` invokes nothing when this is false.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        !self.targets.is_empty()
    }

    /// Read and, where over its threshold, compact each configured side, in order:
    /// the agent side, then the supervisor side(s) in panel list order.
    /// Never returns an error and never panics on a harness's behaviour.
    ///
    /// A set `cancel` ends the verb in flight (that side reports `cancelled`) and
    /// every side not yet started reports `cancelled` too; oneharness leaves a
    /// cancelled compaction's conversation exactly as it was.
    ///
    /// Call it only while no turn is open on the conversation.
    pub fn run(&self, cancel: &AtomicBool) -> Vec<SideCompaction> {
        self.targets
            .iter()
            .map(|target| {
                if cancel.load(Ordering::SeqCst) {
                    target.report(Ending::of(
                        CompactionStatus::Cancelled,
                        "cancelled before this side's compaction started",
                    ))
                } else {
                    target.run(cancel)
                }
            })
            .collect()
    }
}

/// One side the handle holds to its threshold.
#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) side: CompactionSide,
    pub(crate) judge: Option<String>,
    pub(crate) session: String,
    pub(crate) threshold: NonZeroU64,
    pub(crate) kind: TargetKind,
}

/// Whether a side has a harness session to compact.
#[cfg_attr(
    not(feature = "cli"),
    allow(
        dead_code,
        reason = "constructed only by `cli::Plan::idle_compaction`; the handle is crate-root API, \
                  so it is compiled without the `cli` feature that builds one"
    )
)]
#[derive(Clone)]
pub(crate) enum TargetKind {
    /// A `oneharness`-backed side.
    Harness(HarnessSide),
    /// No session to compact, and why.
    Skipped(String),
}

/// Everything a harness-backed side's turns run under, owned.
#[derive(Clone)]
pub(crate) struct HarnessSide {
    /// In process, or by spawning a named `oneharness`.
    pub(crate) seam: Seam,
    /// Which config list the side's turns name, resolved when the side runs by
    /// the same function its turns resolve it with.
    pub(crate) configs: SideConfigs,
    /// The working directory the side's turns run in.
    pub(crate) cwd: PathBuf,
}

/// How a side's turns reach oneharness.
#[cfg_attr(
    not(feature = "cli"),
    allow(
        dead_code,
        reason = "constructed only by `cli::Plan::idle_compaction`; the handle is crate-root API, \
                  so it is compiled without the `cli` feature that builds one"
    )
)]
#[derive(Clone)]
pub(crate) enum Seam {
    /// The linked `oneharness-core`.
    Library,
    /// Spawn this `oneharness`, offering each process to `hook`.
    Process {
        bin: String,
        hook: Option<SharedSpawnHook>,
    },
}

/// The source of a side's config list — see [`crate::oneharness::side_configs`].
#[cfg_attr(
    not(feature = "cli"),
    allow(
        dead_code,
        reason = "constructed only by `cli::Plan::idle_compaction`; the handle is crate-root API, \
                  so it is compiled without the `cli` feature that builds one"
    )
)]
#[derive(Clone)]
pub(crate) enum SideConfigs {
    /// A worker turn's: the worker config, or discovery.
    Worker(Option<PathBuf>),
    /// An evaluator call's: the judge defaults under the judge config, or
    /// discovery.
    Evaluator(Option<PathBuf>),
}

/// What one side came to, before it is labelled with the side it is about.
#[derive(Default)]
struct Ending {
    status: Option<CompactionStatus>,
    context_tokens: Option<u64>,
    context_tokens_after: Option<u64>,
    reason: Option<String>,
}

impl Ending {
    fn of(status: CompactionStatus, reason: impl Into<String>) -> Self {
        Self {
            status: Some(status),
            reason: Some(reason.into()),
            ..Self::default()
        }
    }
}

impl Target {
    fn report(&self, ending: Ending) -> SideCompaction {
        let status = ending.status.unwrap_or(CompactionStatus::Failed);
        let skipped = status == CompactionStatus::Skipped;
        SideCompaction {
            side: self.side,
            judge: self.judge.clone(),
            session: (!skipped).then(|| self.session.clone()),
            threshold: (!skipped).then(|| self.threshold.get()),
            status,
            context_tokens: ending.context_tokens,
            context_tokens_after: ending.context_tokens_after,
            reason: ending.reason,
        }
    }

    fn run(&self, cancel: &AtomicBool) -> SideCompaction {
        let ending = match &self.kind {
            TargetKind::Skipped(reason) => Ending::of(CompactionStatus::Skipped, reason.clone()),
            TargetKind::Harness(side) => side.compact(self, cancel),
        };
        self.report(ending)
    }

    fn role(&self) -> TelemetryRole {
        match self.side {
            CompactionSide::Agent => TelemetryRole::Agent,
            CompactionSide::Supervisor => TelemetryRole::Judge,
        }
    }
}

/// Why a verb did not produce an answer.
enum Fault {
    Cancelled,
    Failed(String),
}

impl HarnessSide {
    fn compact(&self, target: &Target, cancel: &AtomicBool) -> Ending {
        let configs = match crate::oneharness::side_configs(&self.configs, &self.cwd) {
            Ok(configs) => configs,
            Err(e) => {
                return Ending::of(
                    CompactionStatus::Unread,
                    format!(
                        "the config list this side's turns run under could not be resolved: {e}"
                    ),
                )
            }
        };
        let context = match self.read_context(target, &configs, cancel) {
            Ok(context) => context,
            Err(Fault::Cancelled) => {
                return Ending::of(
                    CompactionStatus::Cancelled,
                    "cancelled while reading the size",
                )
            }
            Err(Fault::Failed(reason)) => return Ending::of(CompactionStatus::Unread, reason),
        };
        if context.status == ContextStatus::NotResumable {
            return Ending::of(
                CompactionStatus::Unread,
                context
                    .reason
                    .unwrap_or_else(|| format!("session `{}` is not resumable", target.session)),
            );
        }
        let Some(size) = context.context_tokens else {
            return Ending::of(
                CompactionStatus::UnknownSize,
                context
                    .reason
                    .unwrap_or_else(|| "the conversation's size could not be read".to_string()),
            );
        };
        if size <= target.threshold.get() {
            return Ending {
                status: Some(CompactionStatus::UnderThreshold),
                context_tokens: Some(size),
                ..Ending::default()
            };
        }
        let mut ending = match self.compact_session(target, &configs, cancel) {
            Ok(outcome) => match outcome.status {
                CompactStatus::Completed => Ending {
                    status: Some(CompactionStatus::Compacted),
                    context_tokens_after: outcome.context_tokens_after,
                    ..Ending::default()
                },
                CompactStatus::Cancelled => Ending::of(
                    CompactionStatus::Cancelled,
                    outcome
                        .error
                        .unwrap_or_else(|| "the compaction was cancelled".to_string()),
                ),
                CompactStatus::Failed | CompactStatus::Unsupported => Ending::of(
                    CompactionStatus::Failed,
                    outcome.error.unwrap_or_else(|| {
                        format!("the compaction ended `{}`", outcome.status.as_str())
                    }),
                ),
            },
            Err(Fault::Cancelled) => {
                Ending::of(CompactionStatus::Cancelled, "the compaction was cancelled")
            }
            Err(Fault::Failed(reason)) => Ending::of(CompactionStatus::Failed, reason),
        };
        ending.context_tokens = Some(size);
        ending
    }

    /// `oneharness session context` for the side's session.
    fn read_context(
        &self,
        target: &Target,
        configs: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Result<SessionContext, Fault> {
        match &self.seam {
            Seam::Library => {
                let request = ContextRequest {
                    cwd: self.cwd.clone(),
                    session: target.session.clone(),
                    session_dir: None,
                };
                session_context(&request, configs, false)
                    .map_err(|e| Fault::Failed(format!("oneharness session context refused: {e}")))
            }
            Seam::Process { bin, hook } => {
                let mut args = vec!["session".to_string(), "context".to_string()];
                args.extend(self.verb_args(target, configs));
                let done = spawned(bin, hook.as_ref(), "session-context", target, &args, cancel)?;
                if !done.status.success() {
                    return Err(Fault::Failed(format!(
                        "`{bin} session context` exited {}{}",
                        describe(done.status),
                        said(&done.stderr)
                    )));
                }
                serde_json::from_str(&done.stdout).map_err(|e| {
                    Fault::Failed(format!(
                        "`{bin} session context` answered something that is not its JSON \
                         document ({e})"
                    ))
                })
            }
        }
    }

    /// `oneharness compact` of the side's session.
    fn compact_session(
        &self,
        target: &Target,
        configs: &[PathBuf],
        cancel: &AtomicBool,
    ) -> Result<CompactOutcome, Fault> {
        match &self.seam {
            Seam::Library => {
                let session = NonEmptyString::try_from(target.session.as_str())
                    .map_err(|_| Fault::Failed("the session name is empty".to_string()))?;
                let mut request = CompactRequest::new(session);
                request.cwd = Some(self.cwd.clone());
                request.config = configs.to_vec();
                let token = CancelToken::new();
                let finished = AtomicBool::new(false);
                let outcome = std::thread::scope(|scope| {
                    // The caller's flag, carried onto oneharness's own token.
                    scope.spawn(|| {
                        while !finished.load(Ordering::SeqCst) {
                            if cancel.load(Ordering::SeqCst) {
                                token.cancel();
                                return;
                            }
                            std::thread::sleep(POLL);
                        }
                    });
                    let outcome = compact_session(
                        &request,
                        RunControls {
                            cancel: token.clone(),
                            ..RunControls::default()
                        },
                        None,
                    );
                    finished.store(true, Ordering::SeqCst);
                    outcome
                });
                outcome.map_err(|e| Fault::Failed(format!("oneharness compact refused: {e}")))
            }
            Seam::Process { bin, hook } => {
                let mut args = vec!["compact".to_string()];
                args.extend(self.verb_args(target, configs));
                let done = spawned(bin, hook.as_ref(), "compact", target, &args, cancel)?;
                let outcome: Option<CompactOutcome> = serde_json::from_str(&done.stdout).ok();
                match (done.status.code(), outcome) {
                    (Some(0 | 1), Some(outcome)) => Ok(outcome),
                    _ => Err(Fault::Failed(format!(
                        "`{bin} compact` exited {}{}",
                        describe(done.status),
                        said(&done.stderr)
                    ))),
                }
            }
        }
    }

    /// The flags both verbs share: the session, its project and the config list.
    fn verb_args(&self, target: &Target, configs: &[PathBuf]) -> Vec<String> {
        let mut args = vec![
            "--session".to_string(),
            target.session.clone(),
            "--cwd".to_string(),
            self.cwd.display().to_string(),
        ];
        for config in configs {
            args.push("--config".to_string());
            args.push(config.display().to_string());
        }
        args.push("--format".to_string());
        args.push("json".to_string());
        args
    }
}

/// How often a wait looks at the caller's cancel flag.
const POLL: Duration = Duration::from_millis(20);

/// A spawned verb that ran to its end.
struct Done {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Spawn `bin args`, offered to `hook` as `op`, and wait for it — terminating
/// it the way a turn's `oneharness` is terminated when `cancel` is set.
fn spawned(
    bin: &str,
    hook: Option<&SharedSpawnHook>,
    op: &str,
    target: &Target,
    args: &[String],
    cancel: &AtomicBool,
) -> Result<Done, Fault> {
    let mut spawner = Spawner::default();
    if let Some(hook) = hook {
        spawner.install(hook.clone());
    }
    let mut command = Command::new(bin);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawner
        .spawn(
            &mut command,
            &SpawnContext {
                role: target.role(),
                op,
                program: bin,
            },
            |e| crate::Error::provider(op.to_string(), format!("could not run `{bin}`: {e}")),
        )
        .map_err(|e| Fault::Failed(e.to_string()))?;
    let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let stdout = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
    );
    let stderr = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
    );
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            crate::oneharness::terminate(&mut child);
            let _ = child.wait();
            let _ = stdout.join();
            let _ = stderr.join();
            return Err(Fault::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Fault::Failed(format!("could not wait on `{bin}`: {e}")));
            }
        }
    };
    Ok(Done {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

fn describe(status: ExitStatus) -> String {
    status.code().map_or_else(
        || "on a signal".to_string(),
        |code| format!("with code {code}"),
    )
}

/// `: <last stderr line>`, or nothing when stderr was empty.
fn said(stderr: &str) -> String {
    stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map_or_else(String::new, |line| format!(": {}", line.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(kind: TargetKind) -> Target {
        Target {
            side: CompactionSide::Supervisor,
            judge: Some("alpha".into()),
            session: "run-user-alpha".into(),
            threshold: NonZeroU64::new(10).unwrap(),
            kind,
        }
    }

    #[test]
    fn a_skipped_side_names_no_session_or_threshold() {
        let handle = IdleCompaction::new(vec![target(TargetKind::Skipped("a command".into()))]);
        assert!(handle.is_configured());
        let [outcome] = handle.run(&AtomicBool::new(false)).try_into().unwrap();
        assert_eq!(outcome.status, CompactionStatus::Skipped);
        assert_eq!(outcome.session, None);
        assert_eq!(outcome.threshold, None);
        assert_eq!(outcome.judge.as_deref(), Some("alpha"));
        assert_eq!(outcome.reason.as_deref(), Some("a command"));
    }

    #[test]
    fn a_cancel_before_a_side_starts_reports_it_cancelled() {
        let handle = IdleCompaction::new(vec![target(TargetKind::Skipped("a command".into()))]);
        let [outcome] = handle.run(&AtomicBool::new(true)).try_into().unwrap();
        assert_eq!(outcome.status, CompactionStatus::Cancelled);
        assert_eq!(outcome.session.as_deref(), Some("run-user-alpha"));
        assert!(outcome.reason.unwrap().contains("before"));
    }

    #[test]
    fn no_side_is_not_configured() {
        let handle = IdleCompaction::new(Vec::new());
        assert!(!handle.is_configured());
        assert!(handle.run(&AtomicBool::new(false)).is_empty());
    }

    #[test]
    fn statuses_and_sides_spell_kebab_case() {
        assert_eq!(
            serde_json::to_value(CompactionStatus::UnderThreshold).unwrap(),
            "under-threshold"
        );
        assert_eq!(
            serde_json::to_value(CompactionStatus::UnknownSize).unwrap(),
            "unknown-size"
        );
        assert_eq!(
            serde_json::to_value(CompactionSide::Agent).unwrap(),
            "agent"
        );
    }

    #[test]
    fn the_handle_can_be_sent_to_another_thread() {
        fn check<T: Clone + Send + Sync + 'static>() {}
        check::<IdleCompaction>();
    }
}
