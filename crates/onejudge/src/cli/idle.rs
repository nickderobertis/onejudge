//! Idle compaction from a plan: which conversation each side of a [`Plan`] is
//! (`Plan::idle_compaction`), and the thin `onejudge compact` verb over it.
//!
//! The rules for which session, config list and seam a side runs under are the
//! ones the plan's turns use, read from the same places: the session names from
//! [`agent_session_name`](crate::agent_session_name) /
//! [`supervisor_session_name`](crate::supervisor_session_name) and the panel's
//! `labelled` rule, the seam and config source from the provider the plan builds
//! (`OneharnessProvider::idle_side`). See `docs/idle-compact.md`.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use crate::idle_compact::{CompactionSide, CompactionStatus, IdleCompaction, Target, TargetKind};
use crate::SharedSpawnHook;

use super::config::{Plan, ProviderSpec};
use super::provider::AnyProvider;
use super::CliError;

impl Plan {
    /// The handle that compacts each side of this plan's conversation while it
    /// is idle, holding each to `settings.idle_compact`'s threshold for it.
    ///
    /// Sides, in order: the agent side (when `agent_above_tokens` is set), then
    /// every supervisor side in panel list order (when `supervisor_above_tokens`
    /// is). A side on a `command` or `llmlint` provider has no oneharness session
    /// and is reported `skipped`. With neither threshold set the handle is not
    /// [`configured`](IdleCompaction::is_configured) and invokes nothing.
    ///
    /// Call [`IdleCompaction::run`] only while no turn of this conversation is
    /// open — between a supervisor's close and the next worker turn, or between
    /// two runs continued under one `session`.
    ///
    /// A **sealed** plan's handle is likewise not configured: a compaction runs
    /// outside the conversation, after its live area is gone, and reports what
    /// its child printed (`docs/sealed.md`).
    #[must_use]
    pub fn idle_compaction(&self) -> IdleCompaction {
        if self.domain.is_some() {
            return IdleCompaction::new(Vec::new());
        }
        let thresholds = self.settings.idle_compact;
        let cwd = PathBuf::from(&self.conversation.skill.dir);
        let hook = self.spawn_hook.as_ref();
        let base = &self.settings.session_name;
        let mut targets = Vec::new();
        if let Some(threshold) = thresholds.agent_above_tokens {
            let session = self
                .settings
                .agent_session
                .clone()
                .unwrap_or_else(|| crate::agent_session_name(base));
            targets.push(agent_side(&self.provider, hook, session, threshold, &cwd));
        }
        if let Some(threshold) = thresholds.supervisor_above_tokens {
            let session = crate::supervisor_session_name(base);
            if self.conversation.user.is_none() {
                targets.push(Target {
                    side: CompactionSide::Supervisor,
                    judge: None,
                    session,
                    threshold,
                    kind: TargetKind::Skipped(
                        "the conversation has no simulated user, so no supervisor turn runs and \
                         there is no supervisor conversation to compact"
                            .into(),
                    ),
                });
            } else {
                let at = Place {
                    session,
                    judge: None,
                };
                supervisor_sides(&self.provider, hook, at, threshold, &cwd, &mut targets);
            }
        }
        IdleCompaction::new(targets)
    }
}

/// The session a supervisor side runs under and the label it is reported by.
struct Place {
    session: String,
    judge: Option<String>,
}

/// The agent side of `spec`: its `oneharness` provider's worker side, a split's
/// `skill`, or a provider with no session to compact.
fn agent_side(
    spec: &ProviderSpec,
    hook: Option<&SharedSpawnHook>,
    session: String,
    threshold: NonZeroU64,
    cwd: &std::path::Path,
) -> Target {
    let kind = match spec {
        ProviderSpec::Split { skill, .. } => {
            return agent_side(skill, hook, session, threshold, cwd)
        }
        ProviderSpec::Oneharness { .. } => harness(spec, hook, CompactionSide::Agent, cwd),
        other => no_session(other),
    };
    Target {
        side: CompactionSide::Agent,
        judge: None,
        session,
        threshold,
        kind,
    }
}

/// Every supervisor side of `spec` at `at`, in panel list order: a bare
/// provider's judge side, or each judge of a split's panel under the session the
/// panel hands it — suffixed with its label in a panel of more than one.
fn supervisor_sides(
    spec: &ProviderSpec,
    hook: Option<&SharedSpawnHook>,
    at: Place,
    threshold: NonZeroU64,
    cwd: &std::path::Path,
    out: &mut Vec<Target>,
) {
    let kind = match spec {
        ProviderSpec::Split { judges, .. } => {
            let multi = judges.len() > 1;
            for judge in judges {
                let label = multi.then_some(judge.label.as_str());
                let place = Place {
                    session: crate::history_name::labelled(&at.session, label),
                    judge: label.map(str::to_string).or_else(|| at.judge.clone()),
                };
                supervisor_sides(&judge.provider, hook, place, threshold, cwd, out);
            }
            return;
        }
        ProviderSpec::Oneharness { .. } => harness(spec, hook, CompactionSide::Supervisor, cwd),
        other => no_session(other),
    };
    out.push(Target {
        side: CompactionSide::Supervisor,
        judge: at.judge,
        session: at.session,
        threshold,
        kind,
    });
}

/// A `oneharness` side, described by the provider the plan's turns are run by.
fn harness(
    spec: &ProviderSpec,
    hook: Option<&SharedSpawnHook>,
    side: CompactionSide,
    cwd: &std::path::Path,
) -> TargetKind {
    let provider = match AnyProvider::build(spec) {
        Ok(provider) => provider,
        Err(e) => return TargetKind::Skipped(format!("the provider could not be built: {e}")),
    };
    let provider = match hook {
        Some(hook) => provider.with_spawn_hook(hook.clone()),
        None => provider,
    };
    match provider {
        AnyProvider::Oneharness(provider) => {
            TargetKind::Harness(provider.idle_side(side, cwd.to_path_buf()))
        }
        _ => no_session(spec),
    }
}

/// Why a side on `spec` has nothing to compact.
fn no_session(spec: &ProviderSpec) -> TargetKind {
    TargetKind::Skipped(format!(
        "a `{}` provider keeps no oneharness session, so there is no conversation to compact",
        spec.kind().as_str()
    ))
}

/// `onejudge compact`: build the plan exactly as `onejudge run` would, run its
/// idle compaction once, print the outcomes as one JSON array, and return the
/// exit code — 0 when no side is `failed`, `unread` or `cancelled`, else 1.
pub(super) fn compact(plan: &Plan) -> Result<i32, CliError> {
    let outcomes = plan.idle_compaction().run(&AtomicBool::new(false));
    let json = serde_json::to_string_pretty(&outcomes)
        .map_err(|e| CliError::Config(format!("could not render the outcomes: {e}")))?;
    println!("{json}");
    let troubled = outcomes.iter().any(|outcome| {
        matches!(
            outcome.status,
            CompactionStatus::Failed | CompactionStatus::Unread | CompactionStatus::Cancelled
        )
    });
    Ok(i32::from(troubled))
}
