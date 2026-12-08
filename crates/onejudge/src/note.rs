//! The **note delivery seam**: a role-addressed correction that reaches whichever
//! party of a running conversation is live, while the other party receives it with
//! that party's response.
//!
//! A note delivered to the worker alone leaves the judge evaluating work against a
//! task that never mentioned it; a note that binds the judge alone cannot interrupt
//! the worker. Neither reaches both. This module is the seam that does:
//!
//! * [`Notes::send`] hands one [`Note`] to a running conversation. It is delivered
//!   to **whoever is live** — the worker's turn, the judge's turn, or, between
//!   turns, the next turn to open.
//! * The party that receives it is told **which role it is for** ([`Addressee`]), so
//!   a judge handed an update to the *worker's* task does not take the worker's job
//!   on.
//! * A note may carry a [`Criterion`], and a delivered one enters the acceptance
//!   criteria the judge evaluates against ([`Criteria`]) — at both judging sites —
//!   rather than appearing only as narration.
//! * A note that arrives once the conversation has completed **raises**
//!   ([`Undelivered`]), naming that it was not delivered and why, because a caller
//!   can choose what to do about a refusal and can do nothing at all about a
//!   silence.
//!
//! # Where the shapes are declared
//!
//! Here. onejudge owns the note contract — the message `agent.note@1` (its
//! `agent.` prefix is the message-bus namespace, not the worker party), published
//! as the schema bundle `schemas/note.json` so a client in another language
//! validates against it — and every item below is this crate's own declaration.
//! What it does *not* own is the channel: [`Notes`] and [`NoteInbox`] are the
//! generic `onemessagebus::Sender` and `onemessagebus::Inbox` over these shapes,
//! so a note reaches a live conversation in process, through a spool from another
//! process, or carried to a later one, by one mechanism this crate did not write.
//! The *routing* — which party a taken note reaches, and what its sender is
//! answered — is the conversation's, and lives in the engine.
//!
//! Two consequences of the channel being the bus's, for a caller:
//!
//! * [`Notes::send`] answers the core's `onemessagebus::Undelivered`. This module's
//!   [`Undelivered`] reads it back into the variant it was:
//!   `notes.send(note).map_err(Undelivered::from)`.
//! * **[`Notes::send`] blocks until a turn takes the note** — including a note sent
//!   before the run has started, which is answered [`Accepted::Queued`] only once
//!   the first turn opens. A caller that sends and then runs the engine on the same
//!   thread waits forever. Send from a thread other than the one driving the engine.
//!
//! # What "live delivery" means here
//!
//! An interrupt has never delivered *into* a running turn — oneharness's own
//! control channel aborts the turn and reopens the next one on the same session
//! with the message as its prompt. onejudge pulls that lever itself, in process,
//! for a note addressed to the party whose turn is live, when that turn was opened
//! with control:
//!
//! * A note to the **worker** interrupts the worker's live turn: what the turn had
//!   done stands, and the replacement turn opens with the note
//!   ([`Accepted::Interrupted`]) — *before the judge is consulted*, so the judge
//!   receives it together with the worker's response to it.
//! * A note to the **supervisor** interrupts the judge's live turn, and the
//!   decision the replacement turn takes is the one taken with the note in hand.
//! * Every other note that reaches a live turn — [`Delivery::TurnEnd`], a turn
//!   opened without control, a note addressed to the other party, a redirect
//!   oneharness refused — is delivered once that turn ends, in the turn that
//!   follows ([`Accepted::AtTurnEnd`]); for the judge, the decision taken without
//!   it is discarded and re-taken with it, which costs a second judge invocation.
//! * If the decision a note reaches is completion, **nothing is delivered to the
//!   worker** — the judge passed the work with the note in hand
//!   ([`Accepted::JudgedWith`]).
//!
//! A note is taken from the inbox only when it is about to be presented, so a
//! sender's withdrawal and deadline stay effective until then: a live turn claims
//! only the interrupt notes it can present, and leaves every other note queued.
//! `docs/notes.md` states the whole contract.
//!
//! # Example
//!
//! ```no_run
//! use onejudge::{Addressee, Conversation, Engine, Note, Notes, OneharnessProvider, Settings, Skill, Undelivered};
//!
//! let (notes, inbox) = Notes::channel();
//! let provider = OneharnessProvider::new();
//! let engine = Engine::new(&provider, Settings::new()).with_notes(inbox);
//!
//! // …from another thread, while the conversation runs:
//! std::thread::spawn(move || {
//!     notes
//!         .send(Note::to(Addressee::Worker, "the reviewer asked for a smaller diff"))
//!         .map_err(Undelivered::from)
//! });
//!
//! let outcome = engine.run(&Conversation::single_turn(
//!     Skill::new("demo", ".", "do the work"),
//!     "start",
//! ))?;
//! # let _ = outcome;
//! # Ok::<(), onejudge::Error>(())
//! ```

use onemessagebus::{
    Answered, Carried, Closed, Disposition, Inbox, Message, SchemaId, Sender,
    Undelivered as InboxUndelivered,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Who a note is for.
///
/// Required; there is no default, because a note whose addressee is guessed is a
/// note the judge may read as an instruction to itself. One run saw a simulated
/// user compose a four-point "manager ruling" in-conversation and instruct the
/// worker to post it over the run channel, and the worker complied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Addressee {
    /// An update to the *worker's* task.
    Worker,
    /// An update to the *supervisor's* brief.
    Supervisor,
    /// Addressed to both parties.
    Both,
}

impl Addressee {
    /// The stable wire string (`worker` / `supervisor` / `both`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Addressee::Worker => "worker",
            Addressee::Supervisor => "supervisor",
            Addressee::Both => "both",
        }
    }

    /// Whether this addressee is [`Addressee::Worker`] — the shape a caller that
    /// says nothing gets on a wire format that defaults the field.
    #[must_use]
    pub fn is_worker(&self) -> bool {
        matches!(self, Addressee::Worker)
    }
}

/// Which party of the conversation a delivery reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Party {
    // The doc line below reads "agent" for the worker because it is published
    // verbatim in the protocol-8 judge-seat frame bundle, which changes only with
    // a protocol version bump.
    /// The agent under test.
    Worker,
    /// The simulated user / completion supervisor.
    Supervisor,
}

/// The property a bound note requires of the finished work.
///
/// A validated newtype, checked in the conversion that builds it, so a [`Note`]
/// carrying an unusable criterion is unrepresentable rather than
/// representable-and-refused-somewhere-later. The rules are the ones an
/// orchestrator already enforces on authored plan criteria
/// (`orchestrator/criteria_guard.py` in `nickderobertis/ai-orchestrator`), ported
/// here so the *seam that accepts the note* refuses at the moment of binding
/// rather than at render time — after the turn has been composed — or by the
/// judge, which has already lost.
///
/// What the rules cannot catch, stated plainly: "this is a mechanism the author
/// preferred rather than a property the node owes" needs the author's intent, and
/// no pattern has it. What stands in for it is the rendered framing
/// ([`Criteria::rendered`]), which instructs the judge to evaluate the property a
/// named mechanism was serving.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub struct Criterion(String);

impl Criterion {
    /// The criterion text, trimmed.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Criterion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Criterion({:?})", self.0)
    }
}

impl std::fmt::Display for Criterion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Criterion> for String {
    fn from(criterion: Criterion) -> Self {
        criterion.0
    }
}

impl TryFrom<String> for Criterion {
    type Error = CriterionRefused;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let trimmed = text.trim();
        match refusal(trimmed) {
            Some(why) => Err(CriterionRefused {
                criterion: text,
                why,
            }),
            None => Ok(Criterion(trimmed.to_string())),
        }
    }
}

impl TryFrom<&str> for Criterion {
    type Error = CriterionRefused;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        Criterion::try_from(text.to_string())
    }
}

impl std::str::FromStr for Criterion {
    type Err = CriterionRefused;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Criterion::try_from(text.to_string())
    }
}

/// A criterion the seam refused, naming the text and the rule it broke.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the criterion {criterion:?} was refused: {why}")]
pub struct CriterionRefused {
    /// The offending text, exactly as offered.
    pub criterion: String,
    /// Which rule refused it, and why that rule exists.
    pub why: String,
}

/// What a party reads: a note's prose, guaranteed to be something.
///
/// A validated newtype for the reason [`Criterion`] is one — the invariant belongs
/// to the value rather than to the moment it was built, so a note whose text nobody
/// can read stays unrepresentable for its whole life and not only at construction.
/// Trimmed on the way in, so the same words written with stray whitespace are the
/// same note.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub struct NoteText(String);

impl NoteText {
    /// The note's prose, trimmed.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for NoteText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NoteText({:?})", self.0)
    }
}

impl std::fmt::Display for NoteText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for NoteText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<NoteText> for String {
    fn from(text: NoteText) -> Self {
        text.0
    }
}

impl TryFrom<String> for NoteText {
    type Error = NoteRefused;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(NoteRefused::Blank);
        }
        Ok(NoteText(trimmed.to_string()))
    }
}

impl std::str::FromStr for NoteText {
    type Err = NoteRefused;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        NoteText::try_from(text.to_string())
    }
}

/// One note: what the worker reads, who it is for, and the property it binds.
///
/// Built through [`Note::new`] / [`Note::to`] / [`Note::binding`] and in no other
/// way — `non_exhaustive` closes the struct literal, and deserialization goes
/// through the same conversion — so a note whose text nobody can read, or whose
/// criterion is unusable, is unrepresentable rather than representable and refused
/// somewhere later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "NoteWire")]
#[non_exhaustive]
pub struct Note {
    /// Who the note is for. Required, no default.
    pub addressee: Addressee,
    /// What the addressee reads. Blank is refused by [`NoteText`], so it stays
    /// readable however the field is later assigned.
    pub text: NoteText,
    /// The property the finished work must have, when this note binds one.
    ///
    /// `None` — the default, and the only thing a caller that says nothing gets —
    /// is an ordinary observational note: it reaches whoever is live, it is shown
    /// to the judge as context, and it touches no acceptance criterion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion: Option<Criterion>,
    /// When the note may reach a live turn: by interrupting it (the default), or
    /// only once it ends. Omitted on the wire when it is the default, so a note
    /// written before this field existed reads, and is written, unchanged.
    #[serde(default, skip_serializing_if = "Delivery::is_default")]
    pub delivery: Delivery,
}

/// When a note may reach the party it is addressed to while that party's turn is
/// live.
///
/// On the wire `"interrupt"` or `"turn-end"`. Either way a note that arrives
/// between turns joins the next turn to open; the two differ only for a turn that
/// is running when the note arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Delivery {
    /// Redirect the addressed party's live turn with the note, when that turn was
    /// opened with control; otherwise deliver it once the turn ends.
    #[default]
    Interrupt,
    /// Never interrupt: deliver the note once the live turn ends, in the turn that
    /// follows it.
    TurnEnd,
}

impl Delivery {
    /// Whether this is [`Delivery::Interrupt`], the shape a caller that says
    /// nothing gets — and so the one the wire omits.
    #[must_use]
    pub fn is_default(&self) -> bool {
        matches!(self, Delivery::Interrupt)
    }
}

/// The wire shape a `Note` is deserialized from, so an arriving note is held to the
/// same rules a locally-built one is.
#[derive(Deserialize, JsonSchema)]
struct NoteWire {
    addressee: Addressee,
    text: String,
    #[serde(default)]
    criterion: Option<Criterion>,
    #[serde(default)]
    delivery: Delivery,
}

impl TryFrom<NoteWire> for Note {
    type Error = NoteRefused;

    fn try_from(wire: NoteWire) -> Result<Self, Self::Error> {
        Ok(Note {
            addressee: wire.addressee,
            text: NoteText::try_from(wire.text)?,
            criterion: wire.criterion,
            delivery: wire.delivery,
        })
    }
}

impl Note {
    /// A note addressed to `addressee` that binds nothing.
    ///
    /// # Errors
    /// [`NoteRefused::Blank`] when `text` is empty or whitespace: a note nobody can
    /// read is not a note.
    pub fn new(addressee: Addressee, text: impl Into<String>) -> Result<Self, NoteRefused> {
        Ok(Self {
            addressee,
            text: NoteText::try_from(text.into())?,
            criterion: None,
            delivery: Delivery::Interrupt,
        })
    }

    /// [`Note::new`], panicking on a blank note — for a caller with a literal in
    /// hand, where a blank is a programming error rather than input.
    ///
    /// # Panics
    /// If `text` is empty or whitespace.
    #[must_use]
    pub fn to(addressee: Addressee, text: impl Into<String>) -> Self {
        // llmlint: ignore[no_panics_on_recoverable_errors] `Note::to` keeps the signature and the documented panic it has had since 0.8.1, for a caller holding a literal where blank text is a programming error; `Note::new` beside it is the `Result` for text from outside, and consumers call `to` today.
        Note::new(addressee, text).expect("a note carries text")
    }

    /// Bind this note to a property the finished work must have (builder style).
    ///
    /// # Errors
    /// [`NoteRefused::Criterion`] when the criterion breaks one of the rules
    /// [`Criterion`] documents.
    pub fn binding(mut self, criterion: impl Into<String>) -> Result<Self, NoteRefused> {
        self.criterion = Some(Criterion::try_from(criterion.into())?);
        Ok(self)
    }

    /// Say when this note may reach a live turn (builder style). The default is
    /// [`Delivery::Interrupt`].
    #[must_use]
    pub fn with_delivery(mut self, delivery: Delivery) -> Self {
        self.delivery = delivery;
        self
    }

    /// Whether this note is part of the bar. `criterion.is_some()`.
    #[must_use]
    pub fn binds(&self) -> bool {
        self.criterion.is_some()
    }
}

/// Why a note could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoteRefused {
    /// The note carried no text.
    #[error("a note carries text a party can read; this one was blank")]
    Blank,
    /// The note's criterion broke one of [`Criterion`]'s rules.
    #[error(transparent)]
    Criterion(#[from] CriterionRefused),
}

/// One note as it was handed to a party, with the party it reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeliveredNote {
    /// The note itself, addressee included.
    pub note: Note,
    /// The party that was handed it — **not** the same thing as its addressee: a
    /// note is delivered to whoever is live, and the addressee is what the
    /// recipient is told the note is *for*.
    pub delivered_to: Party,
}

/// What became of one accepted note.
///
/// A [`Disposition`]: on the wire it is `"queued"`, `{"interrupted": {"party": ...}}`,
/// `{"at_turn_end": {"party": ...}}` or `{"judged_with": {"completion_reason": ...}}`,
/// the spelling `oneagentgraph`'s spool mirror carries.
///
/// Exhaustive on purpose: a consumer matching on it must handle every answer, so a
/// new one is a breaking change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accepted {
    /// No turn of the addressed party was live; the next turn to open gets it.
    Queued,
    /// It reached a live turn by interrupting it: the turn was redirected in
    /// process, and oneharness confirmed the replacement turn opened with the note.
    /// Never answered unless that redirect was confirmed.
    Interrupted {
        /// The party whose turn it reached.
        party: Party,
    },
    /// It reached a live turn only once that turn ended, in the turn that followed:
    /// its delivery was [`Delivery::TurnEnd`], the turn was opened without control,
    /// or oneharness refused the redirect. Delivered exactly once.
    AtTurnEnd {
        /// The party whose turn it reached.
        party: Party,
    },
    /// It reached the supervisor, and the decision it reached was completion — so
    /// the work was passed with the note in hand and nothing was delivered to the
    /// worker. Not a failure, and not an [`Undelivered`].
    JudgedWith {
        /// The supervisor's completion reason, decided with the note in hand.
        completion_reason: String,
    },
}

/// Why a note will never be read.
///
/// Returned rather than deferred, because a caller can choose relaunch, tweak or
/// follow-up in response to a refusal and can do nothing at all about a silence.
/// One measured node accepted a note after the worker had reported completion, did
/// another forty minutes of correct work, and was failed for a completion report
/// that preceded its own subsequent commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Undelivered {
    /// The supervisor already answered completion. Carries its reason.
    #[error(
        "the note was not delivered: the conversation's supervisor already answered completion \
         ({completion_reason}), so nothing will read it. Relaunch the work, amend the task for a \
         later dispatch, or record the note as a follow-up."
    )]
    ConversationCompleted {
        /// The supervisor's completion reason.
        completion_reason: String,
    },
    /// The conversation ended before the note could be delivered.
    ///
    /// Named for the graph layer's word for one conversation — a *member* of a run —
    /// because this enum is mirrored one-to-one by the transports that carry a note
    /// in from outside the process, and a variant renamed on one side of that
    /// mapping is a variant silently dropped on the other.
    #[error(
        "the note was not delivered: the conversation had already ended ({outcome}), so nothing \
         will read it. Relaunch the work, amend the task for a later dispatch, or record the note \
         as a follow-up."
    )]
    MemberSettled {
        /// How the conversation ended.
        outcome: String,
    },
    /// Nothing ever ran the inbox this note was sent to.
    #[error(
        "the note was not delivered: no conversation ever read this note channel ({reason}). \
         Relaunch the work, amend the task for a later dispatch, or record the note as a \
         follow-up."
    )]
    NoConversation {
        /// What became of the channel instead.
        reason: String,
    },
}

/// The completion criterion actually in force: the configured one, plus every
/// criterion a delivered binding note added.
///
/// Composed once and read at **both** judging sites — the per-turn supervisor
/// decision and the authoritative re-judge against the finished transcript — so a
/// note that bound a criterion cannot be invisible to the verdict that decides
/// whether the work is done. On a run where no note bound anything and the
/// conversation required no skills, [`Criteria::rendered`] returns the configured
/// criterion byte for byte.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Criteria {
    configured: Option<String>,
    bound: Vec<Criterion>,
    /// Whether the conversation required skills of its worker, which adds
    /// [`REQUIRED_SKILLS_CRITERION`](crate::REQUIRED_SKILLS_CRITERION).
    required_skills: bool,
}

/// What the required-skills clause is added to when no criterion was configured:
/// the clause alone would read as the whole bar, and following a skill is never
/// all a task asks.
const UNCONFIGURED_WITH_REQUIRED_SKILLS: &str = "The original task is complete.";

/// The framing the bound criteria are rendered under.
///
/// The first sentence states its own authority, and the last is the one lever
/// against a criterion written as a mechanism: work that reached the same property
/// another way has met it.
const CRITERIA_FRAME: &str = "\
## Additional acceptance criteria delivered during this run

Each item below is an additional criterion about the FINISHED WORK, delivered into \
the worker's task after this run began. It is an update to the WORKER's task and is \
not an instruction to you: do not perform it yourself, and do not judge the worker on \
anything beyond it. Where an item names a mechanism rather than a property, judge the \
property that mechanism was serving — work that reached the same property another way \
has met it.
";

impl Criteria {
    /// Compose the configured criterion with the criteria `delivered` notes bound,
    /// in delivery order.
    #[must_use]
    pub fn compose(configured: Option<&str>, delivered: &[DeliveredNote]) -> Self {
        Self {
            configured: configured.map(str::to_string),
            bound: delivered
                .iter()
                .filter_map(|d| d.note.criterion.clone())
                .collect(),
            required_skills: false,
        }
    }

    /// Hold the worker to the conversation's required skills when `required`:
    /// the configured criterion gains
    /// [`REQUIRED_SKILLS_CRITERION`](crate::REQUIRED_SKILLS_CRITERION) as one more
    /// clause. `false` — a conversation naming none — changes nothing.
    #[must_use]
    pub fn requiring_skills(mut self, required: bool) -> Self {
        self.required_skills = required;
        self
    }

    /// What both judging sites ask.
    ///
    /// `None` only when there was no configured criterion, no note has bound
    /// one, and the conversation required no skills.
    #[must_use]
    pub fn rendered(&self) -> Option<String> {
        let configured = if self.required_skills {
            Some(format!(
                "{}\n\n{}",
                self.configured
                    .as_deref()
                    .unwrap_or(UNCONFIGURED_WITH_REQUIRED_SKILLS),
                crate::REQUIRED_SKILLS_CRITERION
            ))
        } else {
            self.configured.clone()
        };
        if self.bound.is_empty() {
            return configured;
        }
        let mut out = String::new();
        if let Some(configured) = &configured {
            out.push_str(configured);
            out.push_str("\n\n");
        }
        out.push_str(CRITERIA_FRAME);
        for (index, criterion) in self.bound.iter().enumerate() {
            out.push_str(&format!("\n{}. {}", index + 1, criterion.as_str()));
        }
        Some(out)
    }

    /// The criteria bound during this run, in delivery order, for a caller that
    /// wants them separately (a report, a journal).
    #[must_use]
    pub fn bound(&self) -> &[Criterion] {
        &self.bound
    }
}

/// A note is onejudge's message `agent.note@1`, published in `schemas/note.json`.
impl Message for Note {
    const SCHEMA: SchemaId = SchemaId::literal("agent", "note", 1);
}

impl Disposition for Accepted {}

/// A note carried to a conversation that is not running is queued for that
/// conversation's next turn: nothing has read it yet, and the next turn to open
/// takes it.
impl Carried for Accepted {
    fn carried() -> Self {
        Accepted::Queued
    }
}

/// The caller's end of a running conversation's note channel: `Clone`, and meant
/// to be held by whatever supervises the run from outside it.
///
/// `Notes::channel()` opens the in-process pair; a spool or a carry store is the
/// same sender over another backend (`onemessagebus::Spool::connect`,
/// `onemessagebus::Carry::sender`).
///
/// **[`Notes::send`] blocks until a turn takes the note**, including a note sent
/// before the run has started, which is answered [`Accepted::Queued`] only once the
/// first turn opens. Send from a thread other than the one driving the engine.
pub type Notes = Sender<Note, Accepted>;

/// The conversation's end of the channel.
pub type NoteInbox = Inbox<Note, Accepted>;

/// What a [`NoteInbox`] answers beyond the core's inbox.
pub trait NoteInboxExt {
    /// Every note this inbox has handed to a party, in the order they were
    /// answered — what the judge is shown as context and what [`Criteria`] is
    /// composed from.
    ///
    /// A note answered [`Accepted::Interrupted`] or [`Accepted::AtTurnEnd`] reached
    /// the party it names, and one answered [`Accepted::JudgedWith`] reached the
    /// supervisor. One answered [`Accepted::Queued`] has reached nobody yet, and is
    /// not among them.
    fn delivered(&self) -> Vec<DeliveredNote>;
}

impl NoteInboxExt for NoteInbox {
    fn delivered(&self) -> Vec<DeliveredNote> {
        self.answered()
            .into_iter()
            .filter_map(
                |Answered {
                     message,
                     disposition,
                 }| {
                    let party = match disposition {
                        Accepted::Interrupted { party } | Accepted::AtTurnEnd { party } => party,
                        Accepted::JudgedWith { .. } => Party::Supervisor,
                        Accepted::Queued => return None,
                    };
                    Some(DeliveredNote {
                        note: message,
                        delivered_to: party,
                    })
                },
            )
            .collect()
    }
}

/// The traits a note channel's caller uses, to import at once.
pub mod prelude {
    pub use super::NoteInboxExt;
}

/// A note refusal as the close that carries it: a conversation closing its inbox
/// with one tells every sender waiting on it which of the three it was.
impl From<&Undelivered> for Closed {
    fn from(refusal: &Undelivered) -> Self {
        Closed::new(serde_json::to_string(refusal).unwrap_or_else(|_| refusal.to_string()))
    }
}

/// Why the core's inbox did not answer a note, as the note contract says it.
///
/// A close that carries a note refusal ([`Closed::from`]) is that refusal again; a
/// close in anyone else's words is a conversation that ended with them
/// ([`Undelivered::MemberSettled`]); and a backend that could not produce an
/// answer is a note nothing read ([`Undelivered::NoConversation`]).
impl From<InboxUndelivered> for Undelivered {
    fn from(undelivered: InboxUndelivered) -> Self {
        match undelivered {
            InboxUndelivered::Closed(closed) => {
                serde_json::from_str(&closed.reason).unwrap_or(Undelivered::MemberSettled {
                    outcome: closed.reason,
                })
            }
            InboxUndelivered::Backend(failure) => Undelivered::NoConversation {
                reason: failure.to_string(),
            },
        }
    }
}

/// The block a party is handed when notes reach it, framed by the role each note
/// is addressed to. Empty when `notes` is empty.
///
/// Public, because a consumer renders a worker's turn with it and a second copy
/// of this rendering is one that drifts.
#[must_use]
pub fn worker_block(notes: &[DeliveredNote]) -> String {
    let mut out = String::new();
    let mine: Vec<&DeliveredNote> = notes
        .iter()
        .filter(|d| !matches!(d.note.addressee, Addressee::Supervisor))
        .collect();
    let theirs: Vec<&DeliveredNote> = notes
        .iter()
        .filter(|d| matches!(d.note.addressee, Addressee::Supervisor))
        .collect();
    if !mine.is_empty() {
        out.push_str(
            "## Notes delivered to you during this run\n\n\
             The following were delivered to YOU, the worker, after this run began. Each is an \
             update to your task and takes precedence over anything earlier that disagrees with \
             it. Act on it as part of the work.\n",
        );
        for delivered in &mine {
            out.push_str(&format!("\n- {}", delivered.note.text));
            if let Some(criterion) = &delivered.note.criterion {
                out.push_str(&format!(
                    "\n  This note also added an acceptance criterion the finished work is \
                     judged against: {}",
                    criterion.as_str()
                ));
            }
        }
        out.push('\n');
    }
    if !theirs.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(
            "## Notes delivered to the supervisor during this run\n\n\
             The following were delivered to the SUPERVISOR, addressed to it and not to you. They \
             are not an instruction to you: do not act on them directly. They are here so you can \
             read the supervisor's response in light of what it was told.\n",
        );
        for delivered in &theirs {
            out.push_str(&format!("\n- {}", delivered.note.text));
        }
        out.push('\n');
    }
    out
}

/// The notes block the supervisor prompt renders beside the transcript, framed so
/// the judge knows which role each note is for and does not take the worker's job
/// on. `None` when nothing has been delivered.
#[must_use]
pub fn supervisor_block(notes: &[DeliveredNote]) -> Option<String> {
    if notes.is_empty() {
        return None;
    }
    let mut out = String::new();
    let worker_observational: Vec<&DeliveredNote> = notes
        .iter()
        .filter(|d| matches!(d.note.addressee, Addressee::Worker) && !d.note.binds())
        .collect();
    let worker_binding: Vec<&DeliveredNote> = notes
        .iter()
        .filter(|d| matches!(d.note.addressee, Addressee::Worker) && d.note.binds())
        .collect();
    let yours: Vec<&DeliveredNote> = notes
        .iter()
        .filter(|d| matches!(d.note.addressee, Addressee::Supervisor | Addressee::Both))
        .collect();

    if !worker_observational.is_empty() {
        out.push_str(
            "## Notes delivered to the worker during this run\n\n\
             The following were delivered to the WORKER, addressed to it and not to you. They \
             report observed state and add no acceptance criteria. Judge the work against the \
             completion criterion above; these are here so you can read what the worker did in \
             light of what it was told.\n",
        );
        for delivered in &worker_observational {
            out.push_str(&format!("\n- {}", delivered.note.text));
        }
        out.push('\n');
    }
    if !worker_binding.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(
            "## Notes delivered to the worker during this run, which also added a criterion\n\n\
             The following were delivered to the WORKER, addressed to it and not to you. Each one \
             also added an acceptance criterion, listed with the completion criterion above; the \
             text here is what the worker was told, so you can read what it did in light of it. \
             They are not an instruction to you: do not perform them yourself.\n",
        );
        for delivered in &worker_binding {
            out.push_str(&format!("\n- {}", delivered.note.text));
        }
        out.push('\n');
    }
    if !yours.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(
            "## Notes delivered to you during this run\n\n\
             The following were delivered to YOU, the supervisor. Where one is addressed to both \
             parties it is an update to the worker's task as well, and any acceptance criterion it \
             added is listed with the completion criterion above.\n",
        );
        for delivered in &yours {
            out.push_str(&format!(
                "\n- (addressed to {}) {}",
                delivered.note.addressee.as_str(),
                delivered.note.text
            ));
        }
        out.push('\n');
    }
    Some(out)
}

/// Work the dispatch cannot perform: it happens after the worker settles.
const OUT_OF_DISPATCH: [&str; 7] = [
    "branch publishes",
    "is published",
    "pr is merged",
    "pull request is merged",
    "lands on master",
    "lands on main",
    "deploy",
];

/// A criterion with no content of its own: a lead-in that defers to prose
/// elsewhere, followed by the word it defers with.
const DEFERRAL_LEAD: [&[&str]; 6] = [
    &["of", "the", "shape"],
    &["as"],
    &["exactly", "as"],
    &["in", "the", "form"],
    &["matching", "the", "wording"],
    &["per", "the"],
];
const DEFERRAL_TAIL: [&[&str]; 7] = [
    &["described"],
    &["specified"],
    &["stated"],
    &["set", "out"],
    &["given"],
    &["above"],
    &["below"],
];

/// A demand for a particular string rather than a particular property.
const PHRASE: [&[&str]; 5] = [
    &["verbatim"],
    &["word", "for", "word"],
    &["the", "exact", "phrase"],
    &["the", "exact", "wording"],
    &["the", "exact", "words"],
];

/// Shell binaries whose named invocation inside a code span is procedure rather
/// than property.
const SHELL_BINARIES: [&str; 6] = ["npm", "pnpm", "nx", "cargo", "pytest", "git"];

/// Why `text` cannot be a criterion, or `None` when it can.
fn refusal(text: &str) -> Option<String> {
    if text.is_empty() {
        return Some(
            "it is blank, which is a bar nobody can clear. State the property the finished work \
             must have."
                .into(),
        );
    }
    let lowered = text.to_lowercase();
    for phrase in OUT_OF_DISPATCH {
        if lowered.contains(phrase) {
            return Some(format!(
                "it names '{phrase}' — that is work the dispatch cannot do, so finished work \
                 fails against it. State the worker-side precondition instead."
            ));
        }
    }
    let words = words_of(&lowered);
    if let Some(found) = deferral(&words) {
        return Some(format!(
            "it defers its content to prose elsewhere ('{found}'). A criterion the judge has to \
             reconstruct is one it reconstructs as a wording demand. State the property here, in \
             full."
        ));
    }
    for phrase in PHRASE {
        if let Some(found) = sequence_at(&words, phrase) {
            return Some(format!(
                "it demands a particular string ('{found}') rather than a particular property. The \
                 property can be met and the wording failed."
            ));
        }
    }
    if let Some(found) = version_literal(text) {
        return Some(format!(
            "it names a version literal ('{found}'). A release published between this note being \
             written and the work being judged makes finished work fail against it. State the \
             property that version stands in for."
        ));
    }
    if let Some(found) = code_span_invocation(text, &["just"]) {
        return Some(format!(
            "it names a `just` invocation ('{found}'). Criteria state properties; a judge fails \
             the spelling of a command."
        ));
    }
    if text.contains("&&") {
        return Some(
            "it names a chained shell command ('&&'). Criteria state properties; a judge fails \
             the spelling of a command."
                .into(),
        );
    }
    if let Some(found) = code_span_invocation(text, &SHELL_BINARIES) {
        return Some(format!(
            "it names a shell invocation ('{found}'). Criteria state properties; a judge fails \
             the spelling of a command."
        ));
    }
    None
}

/// Split `text` into lowercase alphanumeric words, the unit the phrase rules match
/// on, so punctuation between them cannot hide a match.
fn words_of(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// The word sequence `phrase` as it appears in `words`, or `None`.
fn sequence_at(words: &[String], phrase: &[&str]) -> Option<String> {
    words
        .windows(phrase.len())
        .find(|window| window.iter().zip(phrase).all(|(word, part)| word == part))
        .map(|window| window.join(" "))
}

/// A deferral lead-in immediately followed by the word it defers with, or the
/// bare `the wording above`.
fn deferral(words: &[String]) -> Option<String> {
    if let Some(found) = sequence_at(words, &["the", "wording", "above"]) {
        return Some(found);
    }
    for lead in DEFERRAL_LEAD {
        for start in 0..words.len() {
            if words[start..].len() < lead.len() {
                continue;
            }
            if !words[start..start + lead.len()]
                .iter()
                .zip(lead)
                .all(|(word, part)| word == part)
            {
                continue;
            }
            let rest = &words[start + lead.len()..];
            for tail in DEFERRAL_TAIL {
                if rest.len() >= tail.len()
                    && rest[..tail.len()]
                        .iter()
                        .zip(tail)
                        .all(|(word, part)| word == part)
                {
                    return Some(format!("{} {}", lead.join(" "), tail.join(" ")));
                }
            }
        }
    }
    None
}

/// A release number written into a criterion. Three shapes, and no bare
/// `<n>.<n>`: an unprefixed two-component number is a duration, a percentage or a
/// schema version far more often than it is a release, and a false refusal blocks
/// correct work.
fn version_literal(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    for start in 0..chars.len() {
        // `<major>.<minor>.<patch>`, optionally prefixed `v` and suffixed.
        if is_boundary(&chars, start) {
            let mut at = start;
            if chars[at] == 'v' {
                at += 1;
            }
            if let Some(end) = dotted(&chars, at, 3) {
                let end = suffix(&chars, end);
                return Some(chars[start..end].iter().collect());
            }
            // `v<major>.<minor>`.
            if chars[start] == 'v' {
                if let Some(end) = dotted(&chars, start + 1, 2) {
                    if !matches!(chars.get(end), Some('.')) {
                        return Some(chars[start..end].iter().collect());
                    }
                }
            }
        }
        // A comparator against `<major>.<minor>`.
        if matches!(chars[start], '>' | '<' | '=' | '~' | '^' | '!') {
            let mut at = start + 1;
            if matches!(chars.get(at), Some('=')) {
                at += 1;
            }
            while matches!(chars.get(at), Some(c) if c.is_whitespace()) {
                at += 1;
            }
            if let Some(end) = dotted(&chars, at, 2) {
                return Some(chars[start..end].iter().collect::<String>().trim().into());
            }
        }
    }
    None
}

/// Whether a token may start at `at`: nothing word-like immediately before it.
fn is_boundary(chars: &[char], at: usize) -> bool {
    at == 0 || !(chars[at - 1].is_alphanumeric() || chars[at - 1] == '_')
}

/// The end of `components` dot-separated digit runs starting at `at`, or `None`.
fn dotted(chars: &[char], at: usize, components: usize) -> Option<usize> {
    let mut at = at;
    for index in 0..components {
        if index > 0 {
            if !matches!(chars.get(at), Some('.')) {
                return None;
            }
            at += 1;
        }
        let digits = chars[at..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        at += digits;
    }
    Some(at)
}

/// Consume a `-`/`+`/`.`-introduced prerelease or build suffix after a version.
fn suffix(chars: &[char], at: usize) -> usize {
    if !matches!(chars.get(at), Some('-' | '+' | '.')) {
        return at;
    }
    let mut end = at + 1;
    while matches!(chars.get(end), Some(c) if c.is_ascii_alphanumeric() || *c == '.' || *c == '-') {
        end += 1;
    }
    end
}

/// A named invocation inside a backtick code span: the shape a judge fails on
/// spelling. Matches oneharness's own rule of a backtick followed by non-backtick
/// text containing `<binary> `.
fn code_span_invocation(text: &str, binaries: &[&str]) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    for (start, c) in chars.iter().enumerate() {
        if *c != '`' {
            continue;
        }
        let end = chars[start + 1..]
            .iter()
            .position(|c| *c == '`')
            .map_or(chars.len(), |offset| start + 1 + offset);
        let span: Vec<char> = chars[start + 1..end].to_vec();
        for binary in binaries {
            let needle: Vec<char> = binary.chars().collect();
            for at in 0..span.len() {
                if !is_boundary(&span, at) || span.len() < at + needle.len() + 1 {
                    continue;
                }
                if span[at..at + needle.len()] == needle[..]
                    && span[at + needle.len()].is_whitespace()
                {
                    return Some(format!("{binary} "));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(addressee: Addressee, text: &str) -> DeliveredNote {
        DeliveredNote {
            note: Note::to(addressee, text),
            delivered_to: Party::Worker,
        }
    }

    #[test]
    fn an_addressee_names_itself_on_the_wire_and_says_which_one_is_the_default() {
        assert_eq!(Addressee::Worker.as_str(), "worker");
        assert_eq!(Addressee::Supervisor.as_str(), "supervisor");
        assert_eq!(Addressee::Both.as_str(), "both");
        // The shape a caller that says nothing gets on a wire format that defaults
        // the field: omitted means the worker, which is what every correction
        // written before this field existed meant.
        assert!(Addressee::Worker.is_worker());
        assert!(!Addressee::Supervisor.is_worker());
        assert_eq!(serde_json::to_string(&Addressee::Both).unwrap(), "\"both\"");
        assert_eq!(
            serde_json::to_string(&Party::Supervisor).unwrap(),
            "\"supervisor\""
        );
    }

    #[test]
    fn a_note_carries_text_a_party_can_read() {
        assert_eq!(
            Note::new(Addressee::Worker, "   \n ").unwrap_err(),
            NoteRefused::Blank
        );
        let plain = Note::new(Addressee::Worker, "  look again at the migration ").unwrap();
        assert!(!plain.binds());
        assert!(plain.criterion.is_none());
        // The invariant is the value's, not the constructor's: it survives being
        // assigned into an existing note, and it trims on the way in either way.
        assert_eq!(plain.text.as_str(), "look again at the migration");
        assert_eq!(plain.text.to_string(), "look again at the migration");
        assert_eq!(plain.text.as_ref(), "look again at the migration");
        assert_eq!(
            format!("{:?}", plain.text),
            "NoteText(\"look again at the migration\")"
        );
        assert_eq!(
            String::from(plain.text.clone()),
            "look again at the migration"
        );
        assert_eq!(
            NoteText::try_from(" \n ".to_string()),
            Err(NoteRefused::Blank)
        );
        assert_eq!("".parse::<NoteText>(), Err(NoteRefused::Blank));
        assert_eq!(
            "still readable".parse::<NoteText>().unwrap().as_str(),
            "still readable"
        );
    }

    #[test]
    fn a_note_arriving_over_the_wire_is_held_to_the_rules_a_local_one_is() {
        let good: Note = serde_json::from_str(
            r#"{"addressee":"both","text":"the bar moved","criterion":"the flag defaults to off"}"#,
        )
        .unwrap();
        assert_eq!(good.addressee, Addressee::Both);
        assert!(good.binds());
        // A note that crossed the boundary is the note that was sent.
        let json = serde_json::to_string(&good).unwrap();
        assert_eq!(serde_json::from_str::<Note>(&json).unwrap(), good);
        // …and the two states the constructors refuse are refused here too, rather
        // than arriving through the one door that skipped them.
        assert!(serde_json::from_str::<Note>(r#"{"addressee":"worker","text":"  "}"#).is_err());
        assert!(serde_json::from_str::<Note>(
            r#"{"addressee":"worker","text":"look","criterion":"the pin moves to 1.2.3"}"#
        )
        .is_err());
    }

    #[test]
    fn a_criterion_round_trips_through_every_conversion_a_caller_has() {
        let text = "the migration path is covered by a test";
        let owned = Criterion::try_from(text.to_string()).unwrap();
        let borrowed = Criterion::try_from(text).unwrap();
        let parsed: Criterion = text.parse().unwrap();
        assert_eq!(owned, borrowed);
        assert_eq!(owned, parsed);
        assert_eq!(owned.to_string(), text);
        assert_eq!(format!("{owned:?}"), format!("Criterion({text:?})"));
        assert_eq!(String::from(owned.clone()), text);
        // Trimmed on the way in, so the same property written with stray whitespace
        // is the same criterion rather than a second one.
        assert_eq!(Criterion::try_from(format!("  {text} ")).unwrap(), owned);
        // …and it survives the wire, since a note crosses one.
        let json = serde_json::to_string(&owned).unwrap();
        assert_eq!(json, format!("{text:?}"));
        assert_eq!(serde_json::from_str::<Criterion>(&json).unwrap(), owned);
        let refused = serde_json::from_str::<Criterion>("\"the pin moves to 1.2.3\"");
        assert!(
            refused.is_err(),
            "a criterion arriving over the wire is held to the same rules"
        );
    }

    /// Every rule, at the shapes that made this host fail finished work, and the
    /// near-misses each one must NOT refuse. A rule that refuses correct work
    /// blocks a caller with no way around it.
    #[test]
    fn each_criterion_rule_refuses_its_shape_and_leaves_the_near_miss_alone() {
        let why =
            |text: &str| refusal(text).unwrap_or_else(|| panic!("expected a refusal: {text}"));

        assert!(why("v1.2 of the pin is in place").contains("version literal"));
        assert!(why("the dependency is >= 2.4").contains("version literal"));
        assert!(why("the crate is at 0.12.1-rc.1").contains("version literal"));
        assert!(why("the criteria are stated as above").contains("defers its content"));
        assert!(why("the answer matches the wording above").contains("defers its content"));
        assert!(why("the reason is set out per the stated shape").contains("defers its content"));
        assert!(why("the heading is word for word the same").contains("particular string"));
        assert!(why("it uses the exact wording").contains("particular string"));
        assert!(why("the branch publishes cleanly").contains("work the dispatch cannot do"));
        assert!(why("`pnpm test` is green").contains("shell invocation"));

        // A bare `<n>.<n>` is a duration, a percentage or a schema version far more
        // often than a release, and refusing it would block correct work.
        assert_eq!(
            refusal("the timeout is 1.5 seconds and coverage holds"),
            None
        );
        assert_eq!(refusal("the report declares schema 0.5"), None);
        // A backticked identifier that is not an invocation is fine, and so is prose
        // that merely mentions a tool without spelling a command.
        assert_eq!(
            refusal("`Report::control` is serialized even when null"),
            None
        );
        assert_eq!(refusal("the cargo manifest declares the new feature"), None);
        // "as" only defers when it is followed by the word it defers with.
        assert_eq!(refusal("the flag is off as a default"), None);
    }

    #[test]
    fn criteria_compose_the_configured_bar_with_what_notes_bound() {
        // Nothing bound: byte-identical to the configured criterion, which is what
        // keeps every run that sends no note unchanged.
        let none = Criteria::compose(Some("the task is done"), &[]);
        assert_eq!(none.rendered().as_deref(), Some("the task is done"));
        assert!(none.bound().is_empty());
        assert_eq!(Criteria::default().rendered(), None);
        assert_eq!(Criteria::compose(None, &[]).rendered(), None);

        let bound = vec![
            DeliveredNote {
                note: Note::to(Addressee::Worker, "first")
                    .binding("the migration is covered")
                    .unwrap(),
                delivered_to: Party::Worker,
            },
            DeliveredNote {
                note: Note::to(Addressee::Both, "second")
                    .binding("the flag defaults to off")
                    .unwrap(),
                delivered_to: Party::Supervisor,
            },
            note(Addressee::Worker, "third, binding nothing"),
        ];
        let composed = Criteria::compose(Some("the task is done"), &bound);
        assert_eq!(
            composed.bound().len(),
            2,
            "a note that binds nothing adds nothing"
        );
        let rendered = composed.rendered().unwrap();
        assert!(rendered.starts_with("the task is done\n\n"));
        assert!(rendered.contains("1. the migration is covered"));
        assert!(rendered.contains("2. the flag defaults to off"));
        assert!(rendered.contains("judge the property that mechanism was serving"));

        // Without a configured criterion the bound ones are the whole bar.
        let alone = Criteria::compose(None, &bound).rendered().unwrap();
        assert!(alone.starts_with("## Additional acceptance criteria"));
    }

    #[test]
    fn required_skills_add_one_clause_to_the_criterion_and_none_change_nothing() {
        let clause = crate::REQUIRED_SKILLS_CRITERION;
        // No required skills: the criterion is what it was, byte for byte.
        let unchanged = Criteria::compose(Some("the task is done"), &[]).requiring_skills(false);
        assert_eq!(unchanged.rendered().as_deref(), Some("the task is done"));
        assert_eq!(
            Criteria::compose(None, &[])
                .requiring_skills(false)
                .rendered(),
            None
        );

        let held = Criteria::compose(Some("the task is done"), &[]).requiring_skills(true);
        assert_eq!(
            held.rendered().unwrap(),
            format!("the task is done\n\n{clause}")
        );
        // With no configured criterion the clause still holds, beside the task.
        let alone = Criteria::compose(None, &[]).requiring_skills(true);
        assert_eq!(
            alone.rendered().unwrap(),
            format!("The original task is complete.\n\n{clause}")
        );
        // A bound criterion follows the clause, under its own frame.
        let bound = [DeliveredNote {
            note: Note::to(Addressee::Worker, "first")
                .binding("the migration is covered")
                .unwrap(),
            delivered_to: Party::Worker,
        }];
        let both = Criteria::compose(Some("the task is done"), &bound)
            .requiring_skills(true)
            .rendered()
            .unwrap();
        assert!(
            both.starts_with(&format!(
                "the task is done\n\n{clause}\n\n## Additional acceptance criteria"
            )),
            "{both}"
        );
        assert!(both.ends_with("1. the migration is covered"), "{both}");
    }

    #[test]
    fn a_party_is_told_which_role_each_note_it_is_handed_is_for() {
        assert_eq!(supervisor_block(&[]), None);
        assert!(worker_block(&[]).is_empty());

        let mixed = vec![
            note(Addressee::Worker, "observed state"),
            DeliveredNote {
                note: Note::to(Addressee::Worker, "and this one moved the bar")
                    .binding("the migration is covered")
                    .unwrap(),
                delivered_to: Party::Worker,
            },
            note(Addressee::Supervisor, "hold the bar where it is"),
            note(Addressee::Both, "the ruling applies to both of you"),
        ];

        let judge = supervisor_block(&mixed).unwrap();
        assert!(judge.contains("## Notes delivered to the worker during this run\n"));
        assert!(judge.contains("They report observed state and add no acceptance criteria"));
        assert!(judge.contains("which also added a criterion"));
        assert!(judge.contains("listed with the completion criterion above"));
        assert!(judge.contains("## Notes delivered to you during this run"));
        assert!(judge.contains("(addressed to supervisor) hold the bar where it is"));
        assert!(judge.contains("(addressed to both) the ruling applies to both of you"));

        let worker = worker_block(&mixed);
        assert!(worker.contains("delivered to YOU, the worker"));
        assert!(worker.contains("Act on it as part of the work"));
        assert!(worker.contains(
            "This note also added an acceptance criterion the finished work is judged against"
        ));
        assert!(worker.contains("## Notes delivered to the supervisor during this run"));
        assert!(worker.contains("addressed to it and not to you"));
    }
}
