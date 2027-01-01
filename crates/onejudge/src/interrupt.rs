//! Redirecting a **live turn** for the conversation's own notes.
//!
//! A note that arrives while the party it addresses is mid-turn reaches that turn
//! by interrupting it, when the turn was opened with control: onejudge pulls the
//! lever itself, through the linked core's `oneharness_core::io::control::send`,
//! against the address the provider said the turn would have
//! ([`Provider::turn_control`](crate::Provider::turn_control)). No new oneharness
//! flag is sent and nothing is spawned for it — the request is a frame on the
//! turn's own control socket, the one `oneharness interrupt` dials.
//!
//! One [`Watch`] runs beside one live turn, on its own thread, because the engine's
//! thread is inside the provider call for the whole of the turn. It answers to one
//! rule: **take a note only when it is about to be presented.**
//!
//! * Until a socket is listening at the address, it takes nothing. A turn opened
//!   without control never has one, so a note sent to it stays untaken — still
//!   withdrawable, its deadline still running — until the turn ends.
//! * It claims only an [`Delivery::Interrupt`] note addressed to the live party
//!   (`Inbox::take_if_within`). Every other note — a [`Delivery::TurnEnd`] note, a
//!   note to the other party — is never taken while the turn runs: it keeps its
//!   place, its sender can still withdraw it, and it never stands in the way of a
//!   later note. It is taken once the turn ends, as a turn-end delivery.
//! * A note it takes is redirected at once. Only `Served { redirected: true }`
//!   counts: oneharness says that only once the replacement turn has opened with
//!   the text, and on every other answer it never writes the text later.
//! * A note it cannot present is handed back untaken with `Delivered::release`,
//!   left out of every later redirect's framing, and never stands in the way of a
//!   later note. What happens to it next depends on why it could not be presented:
//!   - **A refusal that can clear within the turn** — oneharness answered
//!     `no_active_turn` or `not_running`, as it does when the aborted turn has not
//!     ended within its delivery deadline or the socket could not be read — is
//!     retried. The note is offered again once the turn shows activity the
//!     refused attempt had not seen (an event fed to [`Watch::observe`]), and
//!     again after the next refusal, until a redirect is confirmed, the note is
//!     withdrawn or expires, or the turn ends. Never in a loop with nothing new to
//!     try against: a turn that shows no activity is not dialled again. Activity
//!     reaches the watch on a worker turn of an observing or streaming run; on a
//!     turn whose activity the engine does not see, a refused note waits for the
//!     turn's end, as every refused note once did.
//!   - **A refusal that cannot clear within the turn** — a note whose framing is
//!     no redirect at all (past the size a redirect carries), an `unsupported`
//!     answer, or a served answer that opened no replacement turn — is passed
//!     over for the rest of the turn.
//!
//!   Either way a note still untaken when the turn ends is taken then, as a
//!   turn-end delivery: a refusal never drops a note. A released note whose
//!   deadline has passed expires in that same moment.
//!
//! So until the turn ends, an interrupt note to the live party is presented as it
//! arrives, whatever is queued ahead of it and whatever was withdrawn.

use std::path::PathBuf;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use oneharness_core::domain::control::{
    socket_path, ControlReason, ControlRequest, ControlResponse, RedirectInput,
};
use oneharness_core::domain::events::ActionEvent;
use onemessagebus::Delivered;

use crate::control::ControlAddress;
use crate::note::{Accepted, Addressee, DeliveredNote, Delivery, Note, NoteInbox, Party};

/// How often a watch looks for the socket, and waits for a note, while the turn
/// is live. Short against a turn that runs for minutes, and long enough that an
/// idle watch costs nothing measurable.
const POLL: Duration = Duration::from_millis(20);

/// How much of the live turn the engine's own sink had observed: the tool events
/// and the worker's own message text, in order.
#[derive(Debug, Clone, Default)]
pub(crate) struct Observed {
    pub(crate) tools: usize,
    pub(crate) texts: Vec<String>,
}

/// One redirect oneharness confirmed.
pub(crate) struct Redirect {
    /// The note the replacement turn opened with.
    pub(crate) note: Note,
    /// The text the replacement turn was opened with — exactly what the party
    /// was handed.
    pub(crate) input: String,
    /// The sender, still waiting, when its answer depends on what the redirected
    /// turn decides (a supervisor turn); `None` once it has been answered.
    pub(crate) held: Option<Delivered<Note, Accepted>>,
    /// What had been observed of the turn when the redirect was confirmed: the
    /// interrupted turn's share of it.
    pub(crate) at: Observed,
}

/// How a redirected note is rendered for the turn it opens, given every note
/// redirected into this turn so far (the new one last).
pub(crate) type Framing<'a> = Box<dyn Fn(&[DeliveredNote]) -> String + Send + Sync + 'a>;

/// The watch over one live turn.
pub(crate) struct Watch<'a> {
    inbox: &'a NoteInbox,
    party: Party,
    socket: PathBuf,
    /// Set when the conversation is sealed: the socket is then inside the live
    /// area, dialled as a sealed one, and the frames exchanged stay in the
    /// domain.
    seal: Option<&'a crate::sealed::SideSeal>,
    framing: Framing<'a>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    ended: bool,
    observed: Observed,
    /// Every event observed of the turn but what it changed on disk: the turn's
    /// activity, which is what says a refused redirect has something new to be
    /// tried against.
    activity: u64,
}

/// Why a note could not be presented by redirecting the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// The turn may yet take it: worth offering again at its next activity.
    Transient,
    /// Nothing within this turn will change the answer.
    Permanent,
}

impl Refusal {
    /// What oneharness's answer to a redirect says about trying again, or `None`
    /// when the redirect was confirmed.
    fn of(response: &ControlResponse) -> Option<Self> {
        if response.is_redirected() {
            return None;
        }
        Some(match response.reason() {
            // The run, or the turn in it, was not where the redirect needed it at
            // that moment — an abort the harness has not acted on yet, a write
            // that raced the turn's end, a socket that could not be read.
            Some(ControlReason::NoActiveTurn | ControlReason::NotRunning) => Refusal::Transient,
            // The lever does not exist, or the frame is not one it parses.
            Some(ControlReason::Unsupported) => Refusal::Permanent,
            // Served without opening a replacement turn: retrying would abort the
            // turn again for nothing.
            None => Refusal::Permanent,
        })
    }
}

impl<'a> Watch<'a> {
    /// A watch over `party`'s turn at `address`, or `None` when the address has
    /// no socket path on this platform's budget — a turn nothing could dial.
    pub(crate) fn new(
        inbox: &'a NoteInbox,
        party: Party,
        address: &ControlAddress,
        framing: Framing<'a>,
        seal: Option<&'a crate::sealed::SideSeal>,
    ) -> Option<Self> {
        let dir = std::path::Path::new(&address.session_dir);
        let socket = match seal {
            // Never refused for its length: a sealed socket stays under its
            // domain's root however deep that is, and is dialled through an alias.
            Some(_) => oneharness_core::domain::control::sealed_socket_path(dir, &address.session),
            None => socket_path(dir, &address.session).ok()?,
        };
        Some(Self {
            inbox,
            party,
            socket,
            seal,
            framing,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fold one event the engine's sink observed into what a redirect is
    /// measured against.
    pub(crate) fn observe(&self, event: &ActionEvent) {
        // Read off the disk beside the turn and often delivered once it has
        // ended, so it says nothing about whether the turn can take a redirect.
        if event.kind == oneharness_core::domain::file_changes::KIND {
            return;
        }
        let mut state = self.state();
        state.activity += 1;
        if crate::oneharness::tool_event(event).is_some() {
            state.observed.tools += 1;
        } else if event.kind == "message" {
            if let Some(text) = event.output.as_deref().filter(|t| !t.trim().is_empty()) {
                state.observed.texts.push(text.to_string());
            }
        }
    }

    /// The turn is over: the watch takes nothing more.
    pub(crate) fn end(&self) {
        self.state().ended = true;
        self.changed.notify_all();
    }

    fn ended(&self) -> bool {
        self.state().ended
    }

    /// Wait up to [`POLL`] for the turn to end; `true` when it has.
    fn wait(&self) -> bool {
        let state = self.state();
        if state.ended {
            return true;
        }
        self.changed
            .wait_timeout(state, POLL)
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .ended
    }

    /// Whether `note` is one this watch may present by interrupting.
    fn interrupts(&self, note: &Note) -> bool {
        let addressed = match self.party {
            Party::Worker => matches!(note.addressee, Addressee::Worker | Addressee::Both),
            Party::Supervisor => matches!(note.addressee, Addressee::Supervisor | Addressee::Both),
        };
        addressed && note.delivery == Delivery::Interrupt
    }

    /// Deliver `request` to the turn's socket, and hand back oneharness's answer.
    ///
    /// A refusal's words name the socket it could not reach — a path inside the
    /// live area of a sealed conversation — so there the frames exchanged are
    /// kept in the domain and only the answer leaves this function.
    fn send(&self, request: &ControlRequest) -> ControlResponse {
        let Some(seal) = self.seal else {
            return oneharness_core::io::control::send(&self.socket, request);
        };
        let mut frame = None;
        let response =
            oneharness_core::io::control::send_sealed_observed(&self.socket, request, |raw| {
                frame = Some(raw.to_string())
            });
        let party = match self.party {
            Party::Worker => "worker",
            Party::Supervisor => "supervisor",
        };
        seal.vault()
            .interrupt(party, request, &format!("{response:?}"), frame.as_deref());
        response
    }

    /// Redirect the turn with `input`: `None` once oneharness confirmed it, or
    /// why it could not be.
    fn redirect(&self, input: String) -> Option<Refusal> {
        match RedirectInput::new(input) {
            Ok(input) => Refusal::of(&self.send(&ControlRequest::redirect(input))),
            // Past the size a redirect carries: no turn will take it.
            Err(_) => Some(Refusal::Permanent),
        }
    }

    /// The watch's whole life: run on its own thread from the turn's opening to
    /// [`Watch::end`], and hand back every redirect oneharness confirmed.
    pub(crate) fn run(&self) -> Vec<Redirect> {
        let mut redirected: Vec<Redirect> = Vec::new();
        let mut presented: Vec<DeliveredNote> = Vec::new();
        // Nothing is taken before a socket is listening: until then the turn has
        // no lever, and a note taken now could only be handed back.
        while !self.socket.exists() {
            if self.wait() {
                return redirected;
            }
        }
        // Notes this turn can never be redirected with — their framing was no
        // redirect, or oneharness refused it for good: handed back for the turn's
        // end, and passed over for the rest of the turn rather than claimed again
        // on every poll.
        let mut passed_over: Vec<Note> = Vec::new();
        // Notes refused for a reason that can clear within the turn, each with
        // the turn's activity as its last attempt began: offered again only once
        // the turn has shown activity since.
        let mut deferred: Vec<(Note, u64)> = Vec::new();
        while !self.ended() {
            let activity = self.state().activity;
            let Some(delivered) = self.inbox.take_if_within(POLL, |note| {
                self.interrupts(note)
                    && !passed_over.contains(note)
                    && !deferred
                        .iter()
                        .any(|(waiting, at)| waiting == note && *at >= activity)
            }) else {
                continue;
            };
            let note = delivered.message().clone();
            deferred.retain(|(waiting, _)| *waiting != note);
            presented.push(DeliveredNote {
                note: note.clone(),
                delivered_to: self.party,
            });
            let input = (self.framing)(&presented);
            let attempted = self.state().activity;
            if let Some(refusal) = self.redirect(input.clone()) {
                // Never in front of the party, so never in a later redirect's
                // framing either.
                presented.pop();
                match refusal {
                    Refusal::Transient => deferred.push((note, attempted)),
                    Refusal::Permanent => passed_over.push(note),
                }
                delivered.release();
                continue;
            }
            let at = self.state().observed.clone();
            // A worker turn's redirect is the whole delivery, so its sender is
            // answered now; a supervisor's waits on the decision it reaches.
            let held = match self.party {
                Party::Worker => {
                    delivered.answer(Accepted::Interrupted {
                        party: Party::Worker,
                    });
                    None
                }
                Party::Supervisor => Some(delivered),
            };
            redirected.push(Redirect {
                note,
                input,
                held,
                at,
            });
        }
        redirected
    }
}
