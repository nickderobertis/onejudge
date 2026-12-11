# Notes: delivering a role-addressed correction into a running conversation

A note is a correction sent into a conversation that is already running. The seam
exists because the two ways of doing it before reached one party each: a note
delivered to the live *worker* turn never reached the judge, while an amendment
bound the judge and could not interrupt. Neither did both, so a worker and its
judge ended up holding two instructions of equal authority — one measured ruling
was contradicted by the node's own judge seven minutes later, reviewing against a
task that never mentioned it.

Everything here is on the **library surface**. No command line is required at any
layer.

```rust
use onejudge::{Addressee, Conversation, Engine, Note, Notes, Settings, Undelivered};

let (notes, inbox) = Notes::channel();
let engine = Engine::new(&provider, Settings::new()).with_notes(inbox);
// …or, driving the run through a plan: `plan.with_notes(inbox)`.

// From whatever supervises the run, on another thread:
notes
    .send(Note::to(Addressee::Worker, "the reviewer asked for a smaller diff"))
    .map_err(Undelivered::from)?;
```

**Where the shapes are declared.** Here. `Note`, `NoteText`, `Criterion`,
`Addressee`, `Party`, `DeliveredNote`, `Accepted`, `Undelivered`, `Criteria` and the
two renderings (`supervisor_block`, `worker_block`) are **onejudge's own** note
contract — the message `agent.note@1` (whose `agent.` prefix is the message-bus
namespace, kept for compatibility, not the worker party), declared in `crates/onejudge/src/note.rs` and
published as the schema bundle [`schemas/note.json`](../schemas/note.json), which is
what a client in another language validates an arriving note against. `oneagentgraph`
and `onepipeline` import them from `onejudge::note`, so there is still one
declaration. What onejudge does *not* own is the channel: `Notes` and `NoteInbox` are
the `onemessagebus` core's generic `Sender` and `Inbox` over these shapes, so
`Notes::send` answers the core's `onemessagebus::Undelivered`, which
`Undelivered::from` reads back into the note refusal it carries. The routing this
document states — which party a note reaches, and what its sender is answered — is
onejudge's too.

## The rules

**A note interrupts the live turn it is addressed to.** When the party a note
addresses (`Worker`, `Supervisor`, or either for `Both`) is mid-turn, and that turn
was opened with control ([control.md](control.md)), onejudge redirects the turn in
process: the turn is aborted and the replacement turn opens with the note
(`Accepted::Interrupted`). A note may opt out with `Note::with_delivery(
Delivery::TurnEnd)`; on the wire `"delivery": "turn-end"`, omitted when it is the
default `"interrupt"`.

**Every other note reaches the live party once its turn ends** — a `TurnEnd` note,
a note to a turn opened without control, a note addressed to the party that is not
live, a note whose redirect oneharness refused (`Accepted::AtTurnEnd`). It is
delivered exactly once, in the turn that follows.

**The recipient is told who the note is for.** The addressee is what the
*recipient is told*, so a judge handed an update to the worker's task knows it is
one and does not take the worker's job on. One measured run saw a simulated user
compose a four-point "manager ruling" in-conversation and instruct the worker to
post it over the run channel, and the worker complied.

**A note is taken only when it is presented.** onejudge takes a note from its
inbox only at the moment it commits to presenting it, so a sender that offered it
(`Notes::offer`) can still withdraw it, and its `wait_until` deadline still
applies, until then. A note to an uncontrolled turn stays untaken
until the turn ends; a note whose redirect is refused is handed back
(`Delivered::release`) and taken again only when it is next offered — at the
turn's next activity, or once the turn ends — and expires in that same moment if
its deadline has passed. oneharness never delivers the text of
a refused redirect later, so the turn that refused it never receives a note that
has since been withdrawn or has expired.

**The other party receives it with the response.** A note that reached the worker
is in the next `SupervisorQuery` the judge answers, alongside the worker's response
to it. A note that reached the judge is prepended to the user turn the judge's own
message becomes, so the worker cannot act on one without the other.

**If the judge's response is completion, nothing is delivered to the worker.** The
judge passed the work with the note in hand; there is nothing left to correct. The
sender is told so — `Accepted::JudgedWith { completion_reason }` — and that is not
an error.

**Between turns, the next turn gets it** (`Accepted::Queued`).

**A note the conversation's last turn took still reaches the judge.** When the
worker's turn reaches `max_turns` and a delivered note addressed `Supervisor` or
`Both` has been in no supervisor decision yet, onejudge takes one final supervisor
turn with it in hand and opens no further worker turn. That turn's verdict is the
conversation's: `Completed` is the `completion_reason`, an answer of `Continue` —
more work the cap cannot allow — ends the run with a `settled_reason` carrying the
supervisor's words, and an unusable answer settles as it does on any turn. A
conversation reaching the cap with no such note ends exactly as it always did: a
`Worker` note taken by the last turn costs no supervisor turn, and a note a decision
already held is not handed to a final one. A note that arrives during the final
turn has the decision re-taken like any other; no worker turn follows to carry it.

**A note that arrives once the conversation has completed raises.** `Notes::send`
answers `Err`, which `Undelivered::from` reads as `Undelivered::…`, naming that it
was not delivered and why, so the
caller chooses relaunch, tweak or follow-up. The silent half is worse than the loud
half: a note that is accepted and never delivered leaves the caller believing the
correction landed. One measured node accepted a note after its worker had reported
completion, did another forty minutes of correct work, and was then failed for a
completion report that preceded its own subsequent commits.

## The four cases, and what the sender is told

| the note arrives | the worker | the judge | `Notes::send` answers |
| --- | --- | --- | --- |
| **during the worker's turn**, which it interrupts | the live turn is redirected: its words and tool effects so far stand, and the replacement turn opens with the note | receives it **with** the worker's response to it: the next `supervise` carries it in `SupervisorQuery::notes`, and a bound criterion in the criterion in force | `Accepted::Interrupted { party: Worker }` |
| **during the worker's turn**, reaching it at the end | the next turn opens carrying the note, before the supervisor is consulted | as above | `Accepted::AtTurnEnd { party: Worker }` |
| **during the judge's turn**, answering `Continue` | receives it **with** the response: one user turn carrying the note's framing and then the supervisor's own words | its live turn is redirected with the note — or, reaching it at the end, its decision is re-taken with the note in hand; either way that decision is the one that counts | `Accepted::Interrupted { party: Supervisor }`, or `Accepted::AtTurnEnd { party: Supervisor }` when it reached the judge at the end |
| **during the judge's turn**, answering `Completed` | **nothing is delivered** | as above, and the completion was decided with the note in hand | `Accepted::JudgedWith { completion_reason }` |
| **between turns** | the next turn's prompt carries it | the next `supervise` carries it — a final one past `max_turns`, if the turn that took the note was the last and it is addressed to the judge | `Accepted::Queued` |
| **after the conversation ended** | — | — | `Err(Undelivered::…)` |

`Accepted::Interrupted` is answered only when oneharness confirmed the redirect —
`Served { redirected: true }`, which it says only once the replacement turn has
opened with the text.

Two costs, stated where an implementer meets them. A judge decision re-taken at
the end of its turn is a **second judge invocation**, so a caller sending notes
into a tight loop pays per note. And **`Notes::send` blocks until a turn takes the
note** and its disposition is known: for a note sent between turns — *or before the
run has started* — until the next turn opens; for a live turn until that party has
been handed the note (for the judge, until the decision it reached comes back,
because that decision is what distinguishes the `Completed` row). A caller that
sends and then starts the run on the same thread waits forever. Send from a thread
other than the one driving the engine. `Notes::offer` returns once the note is
queued instead, with an `Offer` that waits, waits until a deadline, or withdraws.

**A channel nothing ever read.** An `Engine` holding a note channel that is dropped
without running, and a `Plan` whose provider could not be built, close the channel
so a note sent to it answers `Undelivered::NoConversation`. A bare `NoteInbox` a
caller drops *without* handing it to onejudge is closed by the `onemessagebus`
core, and this crate's `From<onemessagebus::Undelivered>` reads that close as
`Undelivered::MemberSettled` — a known wrong answer, since no member ran, pinned by
`tests/notes.rs` until the mapping is fixed.

## What "live delivery" means

An interrupt has never delivered *into* a running turn. oneharness's own control
channel aborts the turn and reopens the next one on the same session with the
message as its prompt — "committed with the abort, delivered at the turn boundary",
because the agent CLIs discard or refuse a mid-turn frame. onejudge pulls that
lever itself for a note addressed to the live party, in process through the linked
core (`oneharness_core::io::control::send`, the same frame `oneharness interrupt`
sends), so a correction reaches a turn that would otherwise run for hours as soon
as it is sent, and the work already done is kept:

* the **worker's** interrupted turn stands — its words and tool effects stay in the
  transcript as an interrupted turn, followed by the note the replacement turn
  opened with — and the note is the very next thing the worker is handed, before
  any other party is consulted;
* the **judge's** interrupted turn is replaced by one that opens with the note and
  every criterion it bound, and the decision that turn takes is the one taken with
  the note in hand. A note that reaches the judge only at the end of its turn has
  the decision discarded and re-taken, because a decision taken without the note is
  exactly the decision the note exists to change.

A turn opened without control is never interrupted, and nothing is taken from the
inbox while it runs: its notes reach it once it ends, as they always did.

**A live turn claims only what it can present.** During a controlled live turn
onejudge claims from the inbox with `Inbox::take_if_within`, accepting only an
`Interrupt` note addressed to the live party. Every other note — a `TurnEnd` note,
a note to the other party — is never taken while the turn runs: it keeps its place
in the queue, its sender can withdraw it and its deadline runs, and it never
stands in front of a later note. So, for as long as the turn is live:

* an `Interrupt` note to the live party is presented as it arrives, whatever
  `TurnEnd` notes are queued ahead of it and whatever has been withdrawn;
* a `TurnEnd` note stays withdrawable throughout; one that was not withdrawn is
  delivered once the turn ends.

Only the turn's end stops the watch — never a queued note, a withdrawal, an
expiry, or a note it could not present. An `Interrupt` note whose redirect
oneharness does not confirm is handed back, left out of every later redirect's
text, since the party never saw it, and the watch goes on presenting the notes
after it. What happens to it next depends on whether the refusal can clear within
the turn:

* refused `no_active_turn` or `not_running` — the aborted turn did not end within
  oneharness's delivery deadline, or the socket could not be reached at that
  moment — it is offered again at the turn's next activity (a tool call, its
  result, or the party's own text), and again after each refusal, until a redirect
  is confirmed, the note is withdrawn or expires, or the turn ends. A turn that
  shows no activity is not dialled again. Activity reaches the watch on a worker
  turn of an observing or streaming run (`Engine::run_observing`,
  `run_streaming`, and the plan driver's observing entry points); elsewhere a
  refused note waits for the turn's end;
* refused `unsupported`, answered without a replacement turn, or too long to frame
  as a redirect (past oneharness's `MAX_REDIRECT_INPUT_CHARS`) — it is passed over
  for the rest of the turn.

Either way a note still untaken when the turn ends is delivered then.

## A note that moves the bar

`Note::binding(criterion)` makes the note part of what the finished work is judged
against. Omit it — which is what a caller that says nothing gets — and the note
reaches its addressee, is shown to the judge as context, and touches no criterion.

A bound criterion enters the criterion in force at **both** judging sites: the
per-turn supervisor decision, and the authoritative re-judge against the finished
transcript that decides whether the task completed (`Engine::criteria`, read by
`cli::run_plan`). A note that reached only the first would be invisible to the
verdict that decides `done` versus failed.

Two fields rather than one, deliberately. `Note::text` is what the worker reads and
`Note::criterion` is what the judge is held to, because a single field forces one
string to be both an explanation a worker acts on and a property a judge evaluates
— and under time pressure it is written as the first. Two measured nodes were
failed on exactly that: a criterion that named the mechanism its author had in mind
("assert that the script *refuses* an invalid label") failed an implementation that
reached the same property another way.

`Criterion` — like `NoteText`, the note's own prose — is a validated newtype, so a
note carrying an unusable criterion (or text nobody can read) is unrepresentable
rather than refused somewhere later, for the note's whole life and not only at the
moment it was built. `Note` itself is `non_exhaustive` and deserialized through the
same constructor, so there is no door around either check. The rules are the
ones an orchestrator already enforces on authored plan criteria — the upstream is
`orchestrator/criteria_guard.py` in `nickderobertis/ai-orchestrator`, and this is a
port of it:

| refused | why |
| --- | --- |
| blank after trimming | a bar nobody can clear |
| a version literal | it perishes between writing and judging; mid-run it perishes faster |
| a `just`/shell invocation, or a chained command | a judge fails the spelling |
| a demand for a particular string | the property can be met and the wording failed |
| deferral to prose elsewhere | a criterion the judge reconstructs is reconstructed as a wording demand |
| work the dispatch cannot do | "the PR is merged" fails finished work |

**What these rules do not catch, stated plainly rather than implied:** "this is a
mechanism the author preferred rather than a property the node owes" needs the
author's intent, and no pattern has it. Neither of the two incidents above would be
refused by any rule in the table. What stands in for it is the rendered framing —
the criteria the judge is given carry the sentence *"Where an item names a
mechanism rather than a property, judge the property that mechanism was serving —
work that reached the same property another way has met it."*

Because the rules are a port, they exist in two places. Keeping them reconciled is
a gate on the **upstream** side, where both rule sets are visible; this crate pins
its own half with `tests/notes.rs`.

## A sealed conversation's answers

In a conversation sealed in a confidentiality domain a supervisor's reason is
content of the domain, so what a sender reads back is a classification:
`JudgedWith` and `ConversationCompleted` carry `completed`, and `MemberSettled`
how the conversation ended ([sealed.md](sealed.md#one-rule-for-every-outward-string)).

## Also true, and load-bearing

The judge is shown the worker's **full task, including any amendment in force**.
`SupervisorQuery::task` is the conversation's input verbatim — an orchestrator that
folds an amendment into the task it dispatches has already put it there — and a
mid-run amendment is a note addressed to `Both` that binds a criterion, so it
reaches the judge on the bar rather than only in the prose.
