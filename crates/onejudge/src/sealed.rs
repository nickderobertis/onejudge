//! Sealed conversations: a conversation whose sides run inside one oneharness
//! **confidentiality domain** (`docs/sealed.md`).
//!
//! Three things live here, and together they are the whole of what makes a
//! conversation sealed:
//!
//! * the **live area** both sides run in ([`Scope`]) — the one the process
//!   inherited from its opener, else one opened for the conversation and closed
//!   when it ends;
//! * the **vault** ([`Vault`], reached by each side through its [`SideSeal`]),
//!   which keeps what must never leave the domain — a child's stdout and
//!   stderr, oneharness's full report of each turn, the words of a failure — so
//!   it can be stored in the domain store beside the full report;
//! * the **outward shape** of everything onejudge hands back: the functions
//!   here are the one rule every outward string is held to, classification and
//!   activity only.
//!
//! onejudge never names the variable a live area travels in:
//! [`LiveArea::child_env`] is the only source of it, for a child's environment
//! and for this process's own.

// A conversation is sealed through a `Plan`, which is the `cli` feature's: a
// build without it compiles the seams a seal travels through — so both builds
// share one engine and one set of providers — and constructs none.
#![cfg_attr(
    not(feature = "cli"),
    allow(
        dead_code,
        reason = "only the `cli` feature's run driver opens a seal; without it the seams that \
                  carry one are compiled and never reached"
    )
)]

use std::ffi::OsString;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use oneharness_core::domain::report::RunReport;
use oneharness_core::io::confidentiality::{Domain, DomainError, LiveArea};

pub use oneharness_core::io::confidentiality::SealedRef;

use crate::engine::{
    JudgeDecided, JudgeTool, Observation, StreamEvent, TurnAction, TurnMessage, TurnOpened,
};
use crate::error::{Error, ProviderErrorKind};
use crate::report::{JudgeDecision, JudgedTurn, Report, RequiredSkill};
use crate::spawn::SpawnedProcess;
use crate::telemetry::Telemetry;
use crate::transcript::{ToolEvent, Transcript};

/// Why a sealed conversation could not open its domain. Every variant is a
/// classification: none carries a path, a key, or oneharness's own diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SealError {
    /// This process already holds a live area of another domain. The linked
    /// oneharness takes a run's live area from the process environment, so one
    /// process holds one domain at a time; run one process per sealed
    /// conversation, handing each its area through `LiveArea::child_env()`.
    #[error(
        "sealed conversation cannot open domain `{requested}`: this process already holds a \
         live area of domain `{held}`, and one process holds one domain at a time"
    )]
    OtherDomainHeld {
        /// The domain whose live area the process holds.
        held: String,
        /// The domain this conversation resolved to.
        requested: String,
    },
    /// This process is running an unsealed conversation, and the domain's live
    /// area would have to be exported into the environment its turns read:
    /// they would be sealed, or refused, mid-run.
    #[error(
        "sealed conversation cannot open domain `{requested}`: this process is running an \
         unsealed conversation, which the domain's live area would be exported over; run the \
         sealed conversation in a process of its own"
    )]
    BesideUnsealed {
        /// The domain this conversation resolved to.
        requested: String,
    },
    /// An unsealed conversation was started in a process that has exported a
    /// domain's live area for a sealed one: its turns would run in that domain.
    #[error(
        "unsealed conversation cannot run: this process holds a live area of domain `{held}` \
         for a sealed conversation, and every turn started here runs in it; run the two in \
         separate processes"
    )]
    BesideSealed {
        /// The domain whose live area the process holds.
        held: String,
    },
    /// The conversation's worktree is not inside the live area it would run
    /// in. oneharness refuses a sealed turn whose working directory is outside
    /// its live area — the area is the turn's one writable directory — so the
    /// opener places the worktree inside the area it hands down; onejudge never
    /// copies or moves one.
    #[error(
        "sealed conversation cannot run in domain `{domain}`: its worktree is outside the live \
         area it would run in; run it from a worktree inside the area its opener holds"
    )]
    WorktreeOutsideLiveArea {
        /// The domain the conversation resolved to.
        domain: String,
    },
    /// The domain could not be used: undeclared, unreadable, or its key is
    /// unavailable.
    #[error("sealed conversation cannot use domain `{domain}`: {kind}")]
    Domain {
        /// The domain the conversation resolved to.
        domain: String,
        /// oneharness's own classification of what failed.
        kind: DomainFailure,
    },
}

/// Why oneharness could not use a domain — its `DomainError`, which carries no
/// underlying diagnostics by design.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainFailure {
    /// The declaration, a live area, or a name is not one the domain accepts.
    Invalid,
    /// A file of the domain could not be read or written.
    Io,
    /// The domain's key is missing or unusable.
    Key,
    /// Stored content did not authenticate under the domain's key.
    Authentication,
}

impl std::fmt::Display for DomainFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DomainFailure::Invalid => "invalid",
            DomainFailure::Io => "io",
            DomainFailure::Key => "key",
            DomainFailure::Authentication => "authentication",
        })
    }
}

impl SealError {
    pub(crate) fn domain(domain: &str, error: &DomainError) -> Self {
        Self::Domain {
            domain: domain.to_string(),
            kind: match error {
                DomainError::Invalid => DomainFailure::Invalid,
                DomainError::Io => DomainFailure::Io,
                DomainError::Key => DomainFailure::Key,
                DomainError::Authentication => DomainFailure::Authentication,
            },
        }
    }
}

/// The live area this process holds, and how many conversations share it.
struct Held {
    domain: String,
    live: LiveArea,
    /// Whether onejudge opened it (and so exported it, and closes it).
    owned: bool,
    conversations: usize,
    /// What each exported variable held before, restored when the area closes.
    saved: Vec<(String, Option<OsString>)>,
}

/// What this process's conversations hold of its environment.
struct Process {
    held: Option<Held>,
    /// Unsealed conversations running: each reads the environment an exported
    /// live area would change under it.
    unsealed: usize,
}

/// The one lock every read and write of the live-area environment goes
/// through, so no two onejudge threads change the process environment at once.
static PROCESS: Mutex<Process> = Mutex::new(Process {
    held: None,
    unsealed: 0,
});

fn process() -> std::sync::MutexGuard<'static, Process> {
    PROCESS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `name` held in the environment this process was started with: the
/// variable itself, unless onejudge exported a live area over it, in which
/// case what it held before. A plan's domain is resolved from this, so a
/// conversation is never read as sealed by an area another conversation of the
/// same process opened.
pub(crate) fn ambient(name: &str) -> Option<String> {
    let process = process();
    let exported = process
        .held
        .as_ref()
        .and_then(|held| held.saved.iter().find(|(saved, _)| saved == name));
    match exported {
        Some((_, before)) => before
            .as_ref()
            .and_then(|value| value.to_str().map(String::from)),
        None => std::env::var(name).ok(),
    }
}

/// One unsealed conversation's claim that this process's environment stays as
/// it is while it runs.
pub(crate) struct Unsealed;

impl Unsealed {
    /// Start an unsealed conversation, refused in a process that has exported
    /// a live area: every turn started there would run in that domain.
    pub(crate) fn enter() -> Result<Self, SealError> {
        let mut process = process();
        if let Some(held) = process.held.as_ref().filter(|held| held.owned) {
            return Err(SealError::BesideSealed {
                held: held.domain.clone(),
            });
        }
        process.unsealed += 1;
        Ok(Self)
    }
}

impl Drop for Unsealed {
    fn drop(&mut self) {
        let mut process = process();
        process.unsealed = process.unsealed.saturating_sub(1);
    }
}

/// One conversation's hold on its domain's live area.
///
/// The linked oneharness gives a run its live area only through the process
/// environment, so an area onejudge opens is exported for as long as a
/// conversation needs it. Conversations sealed in the **same** domain share the
/// area the first opened; a conversation sealed in a **different** domain is
/// refused ([`SealError::OtherDomainHeld`]); an **inherited** area is used as it
/// stands and never closed.
pub(crate) struct Scope {
    live: LiveArea,
    released: bool,
}

impl Scope {
    /// Enter `domain`'s live area: the one this process inherited, else the one
    /// another conversation of this process already opened, else a new one.
    pub(crate) fn enter(domain: &Domain) -> Result<Self, SealError> {
        let mut process = process();
        if let Some(current) = process.held.as_mut() {
            if current.domain != domain.name() {
                return Err(SealError::OtherDomainHeld {
                    held: current.domain.clone(),
                    requested: domain.name().to_string(),
                });
            }
            current.conversations += 1;
            return Ok(Self {
                live: current.live.clone(),
                released: false,
            });
        }
        let failed = |error: DomainError| SealError::domain(domain.name(), &error);
        let (live, owned, saved) = match domain.inherited_live().map_err(failed)? {
            Some(live) => (live, false, Vec::new()),
            None => {
                if process.unsealed > 0 {
                    return Err(SealError::BesideUnsealed {
                        requested: domain.name().to_string(),
                    });
                }
                let live = domain.open_live(&unique_id("live")).map_err(failed)?;
                let mut saved = Vec::new();
                for (name, value) in live.child_env() {
                    saved.push((name.clone(), std::env::var_os(&name)));
                    std::env::set_var(&name, value);
                }
                (live, true, saved)
            }
        };
        process.held = Some(Held {
            domain: domain.name().to_string(),
            live: live.clone(),
            owned,
            conversations: 1,
            saved,
        });
        Ok(Self {
            live,
            released: false,
        })
    }

    /// The live area both sides of the conversation run in.
    pub(crate) fn live(&self) -> &LiveArea {
        &self.live
    }

    /// Whether `dir` lies inside the live area, compared as oneharness compares
    /// a sealed run's working directory with its area: absolute, with links and
    /// platform aliases followed.
    pub(crate) fn holds(&self, dir: &std::path::Path) -> bool {
        resolved(dir).starts_with(resolved(self.live.path()))
    }

    /// Leave the area; the last conversation out of an area onejudge opened
    /// restores the environment and removes it.
    pub(crate) fn release(&mut self, domain: &str) -> Result<(), SealError> {
        if std::mem::replace(&mut self.released, true) {
            return Ok(());
        }
        let mut process = process();
        let Some(current) = process.held.as_mut() else {
            return Ok(());
        };
        current.conversations = current.conversations.saturating_sub(1);
        if current.conversations > 0 {
            return Ok(());
        }
        let Some(done) = process.held.take() else {
            return Ok(());
        };
        for (name, value) in done.saved {
            match value {
                Some(value) => std::env::set_var(&name, value),
                None => std::env::remove_var(&name),
            }
        }
        if done.owned {
            done.live
                .close()
                .map_err(|error| SealError::domain(domain, &error))?;
        }
        Ok(())
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        // The explicit release reports a failure; this one only guarantees an
        // early return never strands the environment.
        let _ = self.release("");
    }
}

/// `path` made absolute with its existing prefix canonicalized, spelled the way
/// oneharness spells a domain's paths (no Windows verbatim prefix), so a
/// worktree and a live area compare one way however either was written.
fn resolved(path: &std::path::Path) -> std::path::PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut pending = Vec::new();
    let mut existing = absolute.as_path();
    let canonical = loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            break canonical;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                pending.push(name);
                existing = parent;
            }
            _ => return absolute,
        }
    };
    let mut resolved = match canonical
        .to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
    {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => std::path::PathBuf::from(rest),
        _ => canonical,
    };
    resolved.extend(pending.into_iter().rev());
    resolved
}

/// A name no other conversation of this host uses, in the grammar a sealed
/// component takes.
pub(crate) fn unique_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!(
        "onejudge-{prefix}-{nanos:x}-{pid:x}-{n:x}",
        pid = std::process::id(),
        n = NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// One failure of one side, as its classification.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Failure {
    side: String,
    op: String,
    kind: Option<ProviderErrorKind>,
    status: Option<String>,
}

impl Failure {
    /// The classification an outward error carries: the side's label, the
    /// error kind, and the child's exit status or signal when one failed.
    pub(crate) fn classification(&self) -> String {
        let mut text = format!(
            "sealed side {} failed: kind={}",
            self.side,
            self.kind.map_or("unclassified", ProviderErrorKind::as_str)
        );
        if let Some(status) = &self.status {
            text.push_str(&format!(" status={status}"));
        }
        text
    }
}

#[derive(Default, serde::Serialize)]
struct Records {
    /// Every child onejudge ran and captured: its side, exit and both streams.
    children: Vec<serde_json::Value>,
    /// oneharness's full report of every harness turn, child output included.
    harness_reports: Vec<serde_json::Value>,
    /// The control frames exchanged for each interrupt onejudge delivered.
    interrupts: Vec<serde_json::Value>,
    /// The full words of every failure a side returned.
    errors: Vec<serde_json::Value>,
    #[serde(skip)]
    failures: Vec<Failure>,
}

/// Everything a sealed conversation produced that must not leave its domain,
/// kept until the conversation's full report is stored.
#[derive(Default)]
pub(crate) struct Vault {
    records: Mutex<Records>,
}

impl Vault {
    fn records(&self) -> std::sync::MutexGuard<'_, Records> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep the frames of one interrupt onejudge delivered to `party`.
    pub(crate) fn interrupt(
        &self,
        party: &str,
        request: &impl serde::Serialize,
        response: &impl serde::Serialize,
        frame: Option<&str>,
    ) {
        self.records().interrupts.push(serde_json::json!({
            "party": party,
            "request": request,
            "response": response,
            "frame": frame,
        }));
    }

    /// The classification of the failure an error with `context` reports: the
    /// last one recorded for the side that context names, else the last one.
    pub(crate) fn failure_for(&self, context: &str) -> Option<Failure> {
        let records = self.records();
        let labelled = context
            .split_once('[')
            .and_then(|(_, rest)| rest.strip_suffix(']'))
            .map(|label| format!("judge[{label}]"));
        let named = |failure: &&Failure| match &labelled {
            Some(side) => &failure.side == side,
            None => failure.op == context,
        };
        records
            .failures
            .iter()
            .rev()
            .find(named)
            .or_else(|| records.failures.last())
            .cloned()
    }

    /// The document stored in the domain store: `body` (the full report, or the
    /// full failure) beside everything the vault kept.
    pub(crate) fn document(&self, body: serde_json::Value) -> serde_json::Value {
        let mut document = serde_json::json!({
            "type": "onejudge-sealed-report",
            "schema_version": crate::SCHEMA_VERSION,
        });
        if let (Some(document), serde_json::Value::Object(body)) = (document.as_object_mut(), body)
        {
            document.extend(body);
        }
        if let (Some(document), Ok(serde_json::Value::Object(kept))) = (
            document.as_object_mut(),
            serde_json::to_value(&*self.records()),
        ) {
            document.extend(kept);
        }
        document
    }
}

/// Store `document` in `domain`'s store and return the reference naming it.
pub(crate) fn store(domain: &Domain, document: &serde_json::Value) -> Result<SealedRef, SealError> {
    let failed = |error: DomainError| SealError::domain(domain.name(), &error);
    let mut bytes = serde_json::to_vec(document).map_err(|_| failed(DomainError::Io))?;
    bytes.push(b'\n');
    domain
        .store()
        .and_then(|store| store.put("onejudge", &unique_id("report"), &bytes))
        .map_err(failed)
}

/// One side's handle on its conversation's seal: the environment its children
/// are started with, and where what they print is kept.
#[derive(Clone)]
pub(crate) struct SideSeal {
    side: Arc<str>,
    domain: Arc<str>,
    env: Arc<[(String, String)]>,
    /// Where oneharness keeps a sealed run's sessions: inside the live area.
    session_dir: Arc<std::path::Path>,
    vault: Arc<Vault>,
    /// The exit of the last child of this side that failed, until an error
    /// claims it.
    status: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for SideSeal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SideSeal")
            .field("side", &self.side)
            .field("domain", &self.domain)
            .finish_non_exhaustive()
    }
}

impl SideSeal {
    pub(crate) fn new(side: &str, domain: &str, live: &LiveArea, vault: Arc<Vault>) -> Self {
        Self {
            side: side.into(),
            domain: domain.into(),
            env: live.child_env().into(),
            session_dir: live.path().join("session").into(),
            vault,
            status: Arc::default(),
        }
    }

    /// The same seal under another side's label.
    pub(crate) fn labelled(&self, side: &str) -> Self {
        Self {
            side: side.into(),
            status: Arc::default(),
            ..self.clone()
        }
    }

    /// The domain the conversation is sealed in.
    pub(crate) fn domain(&self) -> &str {
        &self.domain
    }

    /// The session store a sealed run binds its control socket under.
    pub(crate) fn session_dir(&self) -> &std::path::Path {
        &self.session_dir
    }

    /// The vault this side's content is kept in.
    pub(crate) fn vault(&self) -> &Arc<Vault> {
        &self.vault
    }

    /// What every child of this side is started with: the live area's
    /// `LiveArea::child_env()`, so any oneharness call it makes is sealed too.
    pub(crate) fn env(&self) -> &[(String, String)] {
        &self.env
    }

    fn status(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep one child's captured output, and its exit if it failed.
    pub(crate) fn child(
        &self,
        op: &str,
        kind: &str,
        status: &std::process::ExitStatus,
        stdout: &[u8],
        stderr: &[u8],
    ) {
        let exit = exit_token(status);
        if !status.success() {
            *self.status() = Some(exit.clone());
        }
        self.vault.records().children.push(serde_json::json!({
            "side": &*self.side,
            "op": op,
            "kind": kind,
            "status": exit,
            "stdout": String::from_utf8_lossy(stdout),
            "stderr": String::from_utf8_lossy(stderr),
        }));
    }

    /// Keep oneharness's full report of one harness turn, and the exit of the
    /// candidate that ran if it failed.
    pub(crate) fn harness(&self, op: &str, report: &RunReport, ran: Option<usize>) {
        if let Some(code) = ran
            .and_then(|index| report.results.get(index))
            .and_then(|result| result.exit_code)
            .filter(|code| *code != 0)
        {
            *self.status() = Some(format!("exit:{code}"));
        }
        self.vault
            .records()
            .harness_reports
            .push(serde_json::json!({
                "side": &*self.side,
                "op": op,
                "report": report,
            }));
    }

    /// Run one call of this side, turning a failure into its classification.
    pub(crate) fn guard<T>(
        &self,
        op: &str,
        call: impl FnOnce() -> crate::Result<T>,
    ) -> crate::Result<T> {
        *self.status() = None;
        call().map_err(|error| self.fail(op, &error))
    }

    /// Keep `error`'s words in the vault and answer with its classification.
    fn fail(&self, op: &str, error: &Error) -> Error {
        let failure = Failure {
            side: self.side.to_string(),
            op: op.to_string(),
            kind: error.kind(),
            status: self.status().take(),
        };
        let message = failure.classification();
        let mut records = self.vault.records();
        records.errors.push(serde_json::json!({
            "side": &*self.side,
            "op": op,
            "error": error.to_string(),
        }));
        records.failures.push(failure);
        match error {
            Error::Invalid(_) => Error::Invalid(message),
            Error::Provider { kind, .. } => Error::Provider {
                context: op.to_string(),
                message,
                kind: *kind,
            },
        }
    }
}

/// `exit:<code>` or `signal:<number>`: a child's end as a classification.
fn exit_token(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("signal:{signal}");
        }
    }
    match status.code() {
        Some(code) => format!("exit:{code}"),
        None => "exit:unknown".to_string(),
    }
}

/// The fixed classification a sealed report's `completion_reason` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Completion {
    /// The supervisor answered completion.
    Completed,
    /// The conversation ended without one.
    NotCompleted,
    /// The conversation reached its turn cap without one.
    TurnLimit,
    /// The run failed.
    Failed,
    /// A sink stopped the run.
    Interrupted,
}

impl Completion {
    /// The token on the wire.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Completion::Completed => "completed",
            Completion::NotCompleted => "not-completed",
            Completion::TurnLimit => "turn-limit",
            Completion::Failed => "failed",
            Completion::Interrupted => "interrupted",
        }
    }
}

/// A tool event as it leaves a domain: that it happened, and in what order.
pub(crate) fn tool_event(event: &ToolEvent) -> ToolEvent {
    ToolEvent {
        kind: event.kind.clone(),
        name: None,
        input: None,
        output: None,
        index: event.index,
        tool_call_id: None,
    }
}

fn decision(decision: &JudgeDecision) -> JudgeDecision {
    JudgeDecision {
        judge: decision.judge.clone(),
        kind: decision.kind.clone(),
        decision: decision.decision,
        reason: String::new(),
        labels: decision.labels.clone(),
        run_id: decision.run_id.clone(),
        posture: decision.posture.as_ref().map(posture),
        events: decision.events.iter().map(tool_event).collect(),
    }
}

fn posture(posture: &crate::JudgePosture) -> crate::JudgePosture {
    crate::JudgePosture {
        mode: posture.mode.clone(),
        source: String::new(),
        config_files: Vec::new(),
    }
}

/// Each judge's decisions as they leave a domain: who decided what, no reason.
pub(crate) fn decisions(turns: &[JudgedTurn]) -> Vec<JudgedTurn> {
    turns
        .iter()
        .map(|turn| JudgedTurn {
            turn: turn.turn,
            decisions: turn.decisions.iter().map(decision).collect(),
        })
        .collect()
}

/// Telemetry as it leaves a domain: timing, usage and identity, with no
/// history file, native session id, configuration path or failure words.
pub(crate) fn telemetry(full: &Telemetry) -> Telemetry {
    let mut shaped = full.clone();
    shaped.agent.session_ids.clear();
    shaped.judge.session_ids.clear();
    for session in &mut shaped.sessions {
        session.session_id.clear();
    }
    for attribution in &mut shaped.attribution {
        attribution.history_file = None;
        attribution.posture = attribution.posture.as_ref().map(posture);
        for fell in &mut attribution.fell_through {
            // The harness that was routed around and the token it was routed
            // around for; oneharness's own classification, never its detail.
            fell.reason = classification_token(&fell.reason);
        }
        for candidate in &mut attribution.candidates {
            candidate.error = None;
            candidate.session_id = None;
        }
    }
    shaped
}

/// `text` when it is one snake_case or kebab-case token, else `unclassified`.
fn classification_token(text: &str) -> String {
    let token = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if token {
        text.to_string()
    } else {
        "unclassified".to_string()
    }
}

/// The processes a run spawned as they leave a domain: role, op, pid and the
/// embedder's own group, without the program each was started as.
pub(crate) fn processes(full: &[SpawnedProcess]) -> Vec<SpawnedProcess> {
    full.iter()
        .map(|process| SpawnedProcess {
            program: String::new(),
            ..process.clone()
        })
        .collect()
}

fn required_skills(full: &[RequiredSkill]) -> Vec<RequiredSkill> {
    full.iter()
        .map(|skill| RequiredSkill {
            skill_md: String::new(),
            ..skill.clone()
        })
        .collect()
}

/// `full` as it leaves `domain`: classification and activity only, naming the
/// full report by `sealed_report`.
pub(crate) fn report(
    full: &Report,
    domain: &str,
    completion: Completion,
    sealed_report: SealedRef,
) -> Report {
    Report {
        schema_version: full.schema_version,
        domain: Some(domain.to_string()),
        sealed_report: Some(sealed_report),
        transcript: Transcript {
            messages: Vec::new(),
        },
        verdicts: full
            .verdicts
            .iter()
            .map(|verdict| crate::NamedVerdict {
                criterion: String::new(),
                kind: verdict.kind,
                verdict: crate::JudgeVerdict {
                    value: verdict.verdict.value,
                    reason: String::new(),
                    usage: verdict.verdict.usage.clone(),
                },
            })
            .collect(),
        assessment: None,
        completion_reason: Some(completion.as_str().to_string()),
        settled_reason: full
            .settled_reason
            .as_deref()
            .map(|reason| crate::engine::Settlement::of(reason).as_str().to_string()),
        judge_decisions: decisions(&full.judge_decisions),
        required_skills: required_skills(&full.required_skills),
        usage: full.usage.clone(),
        telemetry: full.telemetry.as_ref().map(telemetry),
        processes: processes(&full.processes),
        // An address is a session store under the domain root, and a refusal is
        // oneharness's own words: neither leaves. That control was asked for and
        // what came of it is the classification.
        control: None,
        control_unavailable: control_token(full.control.is_some(), &full.control_unavailable),
        supervisor_control: None,
        supervisor_control_unavailable: control_token(
            full.supervisor_control.is_some(),
            &full.supervisor_control_unavailable,
        ),
        stopped_early: full.stopped_early,
    }
}

fn control_token(open: bool, unavailable: &Option<String>) -> Option<String> {
    if open {
        Some("sealed".to_string())
    } else {
        unavailable.as_ref().map(|_| "unavailable".to_string())
    }
}

/// Deliver each observation to `sink` as it leaves a domain.
///
/// A turn's opening, its events, its reply and its close all still arrive, in
/// order — that the conversation is moving is exactly what an outside reader is
/// owed — but an instruction, a reply and a reason arrive empty, and an event is
/// oneharness's own outward shape of it (`domain::shape::event`). The opening of
/// a history is not delivered: every field of it locates the store.
pub(crate) fn observe(
    observation: &Observation<'_>,
    sink: &mut dyn FnMut(&Observation<'_>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    match observation {
        Observation::TurnOpened(opened) => sink(&Observation::TurnOpened(TurnOpened {
            turn: opened.turn,
            role: opened.role,
            instruction: "",
            started_at: opened.started_at.clone(),
        })),
        Observation::HistoryBegun(_) => ControlFlow::Continue(()),
        Observation::Tool(tool) => {
            let event = tool_event(tool.event);
            sink(&Observation::Tool(StreamEvent {
                turn: tool.turn,
                event: &event,
            }))
        }
        Observation::Action(action) => {
            let event = oneharness_core::domain::shape::event(action.event);
            sink(&Observation::Action(TurnAction {
                turn: action.turn,
                event: &event,
            }))
        }
        Observation::Message(message) => sink(&Observation::Message(TurnMessage {
            turn: message.turn,
            role: message.role,
            text: "",
        })),
        Observation::TurnClosed(closed) => sink(&Observation::TurnClosed(crate::TurnClosed {
            turn: closed.turn,
            role: closed.role,
            usage: closed.usage,
            started_at: closed.started_at.clone(),
            finished_at: closed.finished_at.clone(),
            harness: closed.harness.clone(),
            model: closed.model.clone(),
        })),
        Observation::JudgeDecided(decided) => sink(&Observation::JudgeDecided(JudgeDecided {
            turn: decided.turn,
            judge: decided.judge,
            kind: decided.kind,
            decision: decided.decision,
            reason: "",
            run_id: decided.run_id,
        })),
        Observation::JudgeTool(tool) => {
            let event = tool_event(tool.event);
            sink(&Observation::JudgeTool(JudgeTool {
                turn: tool.turn,
                judge: tool.judge,
                event: &event,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_classified_by_side_kind_and_status_and_nothing_else() {
        let failure = Failure {
            side: "judge[scan]".into(),
            op: "supervisor".into(),
            kind: Some(ProviderErrorKind::Protocol),
            status: Some("exit:3".into()),
        };
        assert_eq!(
            failure.classification(),
            "sealed side judge[scan] failed: kind=protocol status=exit:3"
        );
        let unclassified = Failure {
            status: None,
            kind: None,
            ..failure
        };
        assert_eq!(
            unclassified.classification(),
            "sealed side judge[scan] failed: kind=unclassified"
        );
    }

    #[test]
    fn a_domain_failure_is_named_by_oneharnesss_own_classification() {
        for (error, token) in [
            (DomainError::Invalid, "invalid"),
            (DomainError::Io, "io"),
            (DomainError::Key, "key"),
            (DomainError::Authentication, "authentication"),
        ] {
            assert_eq!(
                SealError::domain("acme", &error).to_string(),
                format!("sealed conversation cannot use domain `acme`: {token}")
            );
        }
    }

    #[test]
    fn a_fell_through_reason_leaves_only_as_a_token() {
        assert_eq!(classification_token("rate_limit"), "rate_limit");
        assert_eq!(classification_token("quota"), "quota");
        assert_eq!(classification_token("the model said no"), "unclassified");
        assert_eq!(classification_token(""), "unclassified");
    }

    #[test]
    fn the_sealed_doc_states_every_token_and_message_this_build_writes() {
        // `docs/sealed.md` restates the fixed classifications and the refusals a
        // caller branches on; this is what keeps that restatement from drifting.
        let doc = include_str!("../../../docs/sealed.md");
        let mut written: Vec<String> = [
            Completion::Completed,
            Completion::NotCompleted,
            Completion::TurnLimit,
            Completion::Failed,
            Completion::Interrupted,
        ]
        .iter()
        .map(|completion| format!("`{}`", completion.as_str()))
        .collect();
        written.extend(
            [
                crate::engine::Settlement::Noop,
                crate::engine::Settlement::TurnLimit,
                crate::engine::Settlement::NoInstruction,
                crate::engine::Settlement::Unparseable,
            ]
            .iter()
            .map(|settlement| format!("`{}`", settlement.as_str())),
        );
        written.push(
            Failure {
                side: "judge[scan]".into(),
                op: "supervisor".into(),
                kind: Some(ProviderErrorKind::Protocol),
                status: Some("exit:3".into()),
            }
            .classification(),
        );
        for name in [
            "OtherDomainHeld",
            "BesideSealed",
            "BesideUnsealed",
            "WorktreeOutsideLiveArea",
            "SealError::Domain",
        ] {
            written.push(format!("`{name}`"));
        }
        for token in ["`sealed`", "`unavailable`", "`domain`", "`sealed_report`"] {
            written.push(token.to_string());
        }
        for needle in written {
            assert!(
                doc.contains(&needle),
                "docs/sealed.md does not state {needle}"
            );
        }
    }

    #[test]
    fn ids_are_distinct_and_one_safe_component() {
        let (a, b) = (unique_id("live"), unique_id("live"));
        assert_ne!(a, b);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }
}
