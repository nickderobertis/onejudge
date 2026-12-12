//! End-to-end journeys for a note **interrupting** the live turn it is addressed
//! to — and for every note that does not, being delivered once that turn ends.
//!
//! Each journey runs a real onejudge conversation with oneharness running for real
//! **in process** (`OneharnessProvider`, the linked `oneharness-core`), and doubles
//! only the paid harness: `onejudge-fake-harness`, pinned as `claude-code` through
//! ordinary `[harness.claude-code] bin` config. So the redirect is the real one —
//! oneharness's own control socket, its own interrupt frame on the harness's
//! stdin, its own replacement turn — and what the double recorded is what the
//! harness was really handed.
//!
//! **How a live turn is held.** `[[worker-dwell:MS:PATH]]` / `[[judge-dwell:…]]`
//! hold the party's first turn open and touch `PATH` as it opens; the sending
//! thread waits for that file, so the note demonstrably arrives mid-turn. The hold
//! is long (it is never meant to run out on its own) and ends early when the
//! journey creates `PATH.release`, or when oneharness's interrupt aborts it. The
//! `[[worker-log:…]]` / `[[judge-log:…]]` record is the harness's own account:
//! every prompt it was handed, and whether a held turn was aborted or finished.
#![cfg(unix)]

use std::time::{Duration, Instant};

use onejudge::{
    Accepted, Addressee, Conversation, Delivery, Engine, Message, Note, NoteInbox, Notes,
    OneharnessProvider, Party, Role, Settings, SimulatedUser, Skill, Undelivered,
};
use onejudge_test_doubles::{self as doubles, support};
use onemessagebus::Unanswered;

use support::{await_path, scratch_path, use_private_session_store};

onejudge_test_doubles::isolate_oneharness_environment!();

const NOTE: &str = "the reviewer asked for a smaller diff before this lands";
const CRITERION: &str = "the diff touches only the parser module";

/// A hold far longer than any journey waits, so a turn that ends early ended
/// because something ended it.
const HOLD_MS: u64 = 30_000;

/// A project whose oneharness config pins `claude-code` to the fake-harness
/// double, for both parties.
fn harness_project(name: &str) -> std::path::PathBuf {
    let dir = scratch_path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("oneharness.toml"),
        format!(
            "harnesses = [\"claude-code\"]\nhistory_dir = {:?}\n\n[harness.claude-code]\nbin = {:?}\n",
            dir.join("history").display().to_string(),
            doubles::fake_harness(),
        ),
    )
    .unwrap();
    dir
}

/// The in-process provider over `dir`'s harness, with turn control as asked.
fn provider(dir: &std::path::Path, control: bool) -> OneharnessProvider {
    OneharnessProvider::new()
        .with_judge_config(dir.join("oneharness.toml"))
        .with_streaming(true)
        .with_control(control)
}

/// One line the double logged for a party's turns.
#[derive(Debug, PartialEq)]
enum Logged {
    Prompt(String),
    Aborted,
    Finished,
}

fn log(path: &std::path::Path) -> Vec<Logged> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).expect("one JSON line");
            match line["event"].as_str() {
                Some("prompt") => Logged::Prompt(line["text"].as_str().unwrap().to_string()),
                Some("aborted") => Logged::Aborted,
                Some("finished") => Logged::Finished,
                other => panic!("an unknown turn-log event {other:?}"),
            }
        })
        .collect()
}

fn prompts(logged: &[Logged]) -> Vec<&str> {
    logged
        .iter()
        .filter_map(|line| match line {
            Logged::Prompt(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The file a held turn touches as it opens, and the release file beside it
/// (`<marker>.release`), both cleared of an earlier run.
fn hold_marker(name: &str) -> std::path::PathBuf {
    let marker = scratch_path(&format!("{name}.held"));
    let _ = std::fs::remove_file(release_of(&marker));
    marker
}

fn release_of(marker: &std::path::Path) -> std::path::PathBuf {
    let mut name = marker.as_os_str().to_owned();
    name.push(".release");
    std::path::PathBuf::from(name)
}

/// End a hold early, as a turn that ran its course.
fn release(marker: &std::path::Path) {
    std::fs::write(release_of(marker), b"go\n").unwrap();
}

fn binding_note(addressee: Addressee) -> Note {
    Note::to(addressee, NOTE)
        .binding(CRITERION)
        .expect("a property, not a procedure")
}

#[test]
fn a_worker_note_interrupts_the_workers_live_turn_and_the_judge_decides_with_it() {
    let _store = use_private_session_store("note-int-worker");
    let dir = harness_project("note-int-worker");
    let held = hold_marker("note-int-worker");
    let worker_log = scratch_path("note-int-worker.worker.log");
    let judge_log = scratch_path("note-int-worker.judge.log");
    let (notes, inbox) = Notes::channel();

    let sending = std::thread::spawn({
        let held = held.clone();
        move || {
            await_path(&held, "the worker's turn never opened");
            notes.send(binding_note(Addressee::Worker))
        }
    });

    let provider = provider(&dir, true);
    let engine = Engine::new(
        &provider,
        Settings::new().with_session_name("note-int-worker"),
    )
    .with_notes(inbox);
    let started = Instant::now();
    let outcome = engine
        .run_streaming(
            &Conversation::multi_turn(
                Skill::new(
                    "demo",
                    dir.to_str().unwrap(),
                    format!(
                        "[[say:reading the parser first]][[event:cat parser.rs]]\
                         [[worker-dwell:{HOLD_MS}:{}]][[worker-log:{}]][[reply:trimmed the diff]]",
                        held.display(),
                        worker_log.display()
                    ),
                ),
                "make the change",
                SimulatedUser::new(format!(
                    "A reviewer. [[judge-log:{}]][[evaluate]]",
                    judge_log.display()
                ))
                .done_when("the change is made")
                .max_turns(3),
            ),
            &mut |_| std::ops::ControlFlow::Continue(()),
        )
        .expect("a run whose turn a note interrupted is an ordinary run");

    assert_eq!(
        sending.join().unwrap(),
        Ok(Accepted::Interrupted {
            party: Party::Worker
        }),
        "a note that redirected the live turn says so"
    );
    assert!(
        started.elapsed() < Duration::from_millis(HOLD_MS / 2),
        "the held turn was not cut short: {:?}",
        started.elapsed()
    );

    // The harness's own account: the held turn was aborted and never finished,
    // and the very next prompt it was handed is the note — once.
    let logged = log(&worker_log);
    assert_eq!(logged.len(), 3, "{logged:?}");
    assert_eq!(logged[1], Logged::Aborted, "{logged:?}");
    assert!(!logged.contains(&Logged::Finished), "{logged:?}");
    let next = prompts(&logged)[1];
    assert_eq!(next.matches(NOTE).count(), 1, "{next}");
    assert!(next.contains("delivered to YOU, the worker"), "{next}");

    // The transcript keeps the interrupted turn — its words and its tool call
    // stand — then the note it was redirected with, then the reply.
    let messages = &outcome.transcript.messages;
    assert_eq!(messages[1].role, Role::Assistant);
    assert_eq!(messages[1].content, "reading the parser first");
    assert_eq!(messages[1].events.len(), 1, "{:?}", messages[1].events);
    assert_eq!(messages[2], Message::user(next));
    assert_eq!(messages[3].role, Role::Assistant);
    assert_eq!(messages[3].content, "trimmed the diff");

    // The judge decided afterwards, with the note in hand and its criterion in the
    // bar it judged against.
    let judged = log(&judge_log);
    let first = prompts(&judged)[0];
    assert!(first.contains(NOTE), "{first}");
    assert!(
        first.contains("## Additional acceptance criteria delivered during this run")
            && first.contains(&format!("1. {CRITERION}")),
        "the judge's criteria did not include the note's: {first}"
    );
    assert_eq!(
        engine
            .criteria(Some("the change is made"))
            .bound()
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>(),
        [CRITERION]
    );
    let delivered = engine.delivered_notes();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].delivered_to, Party::Worker);
}

#[test]
fn a_worker_turn_redirected_three_times_keeps_every_tool_event_once_and_is_judged() {
    // #250: one call redirected again and again, with tool events observed between
    // the redirects. The first turn observes four events, so the second redirect's
    // cumulative count (five) is past the two events the first drain left — the
    // crossed bound that panicked the rebuild after the work was done.
    let _store = use_private_session_store("note-int-thrice");
    let dir = harness_project("note-int-thrice");
    let holds: Vec<_> = (0..3)
        .map(|k| hold_marker(&format!("note-int-thrice-{k}")))
        .collect();
    let worker_log = scratch_path("note-int-thrice.worker.log");
    let judge_log = scratch_path("note-int-thrice.judge.log");
    let notes_sent = ["first note", "second note", "third note"];
    let (notes, inbox) = Notes::channel();

    let sending = std::thread::spawn({
        let holds = holds.clone();
        move || {
            holds
                .iter()
                .zip(notes_sent)
                .map(|(held, text)| {
                    await_path(held, "the worker's held turn never opened");
                    notes.send(Note::to(Addressee::Worker, text))
                })
                .collect::<Vec<_>>()
        }
    });

    let provider = provider(&dir, true);
    let engine = Engine::new(
        &provider,
        Settings::new().with_session_name("note-int-thrice"),
    )
    .with_notes(inbox);
    let outcome = engine
        .run_streaming(
            &Conversation::multi_turn(
                Skill::new(
                    "demo",
                    dir.to_str().unwrap(),
                    format!(
                        "[[say:reading]][[event:e0]][[event:e1]][[event:e2]][[event:e3]]\
                         [[worker-dwell:{HOLD_MS}:{}]]\
                         [[redirect-event:1:e4]][[redirect-dwell:1:{HOLD_MS}:{}]]\
                         [[redirect-event:2:e5]][[redirect-dwell:2:{HOLD_MS}:{}]]\
                         [[redirect-event:3:e6]]\
                         [[worker-log:{}]][[reply:all three notes handled]]",
                        holds[0].display(),
                        holds[1].display(),
                        holds[2].display(),
                        worker_log.display()
                    ),
                ),
                "make the change",
                SimulatedUser::new(format!(
                    "A reviewer. [[judge-log:{}]][[evaluate]]",
                    judge_log.display()
                ))
                .done_when("the change is made")
                // Each interrupted turn is a turn of its own, so the cap leaves room
                // for the four this call holds and the supervisor after them.
                .max_turns(6),
            ),
            &mut |_| std::ops::ControlFlow::Continue(()),
        )
        .expect("a turn redirected three times is an ordinary run");

    assert_eq!(
        sending.join().unwrap(),
        vec![
            Ok(Accepted::Interrupted {
                party: Party::Worker
            });
            3
        ],
        "every note redirected the live turn"
    );
    let logged = log(&worker_log);
    assert_eq!(
        logged.iter().filter(|l| **l == Logged::Aborted).count(),
        3,
        "{logged:?}"
    );
    assert!(!logged.contains(&Logged::Finished), "{logged:?}");

    // One assistant turn per redirect, then the reply; each note is the user turn
    // its replacement opened with; and the events are split where each redirect
    // landed — every one exactly once, in order.
    let messages = &outcome.transcript.messages;
    let shape: Vec<(Role, Vec<String>)> = messages
        .iter()
        .map(|m| {
            (
                m.role,
                m.events
                    .iter()
                    .map(|e| {
                        e.input
                            .as_ref()
                            .and_then(|input| input["command"].as_str())
                            .unwrap_or_default()
                            .to_string()
                    })
                    .collect(),
            )
        })
        .collect();
    let commands = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(
        shape[..8],
        [
            (Role::User, vec![]),
            (Role::Assistant, commands(&["e0", "e1", "e2", "e3"])),
            (Role::User, vec![]),
            (Role::Assistant, commands(&["e4"])),
            (Role::User, vec![]),
            (Role::Assistant, commands(&["e5"])),
            (Role::User, vec![]),
            (Role::Assistant, commands(&["e6"])),
        ],
        "{messages:#?}"
    );
    assert_eq!(messages[1].content, "reading");
    for (k, text) in notes_sent.iter().enumerate() {
        assert!(messages[2 + 2 * k].content.contains(text), "{messages:#?}");
    }
    assert_eq!(messages[7].content, "all three notes handled");

    // …and the supervisor's verdict is delivered, as for a turn redirected once.
    assert!(!outcome.stopped_early, "{outcome:?}");
    assert_eq!(
        outcome.completion_reason.as_deref(),
        Some("evaluated"),
        "{outcome:?}"
    );
    assert!(outcome.settled_reason.is_none(), "{outcome:?}");
    assert_eq!(prompts(&log(&judge_log)).len(), 1);
    assert_eq!(engine.delivered_notes().len(), 3);
}

#[test]
fn a_supervisor_note_redirects_the_judges_live_turn_and_its_decision_carries_the_criterion() {
    let _store = use_private_session_store("note-int-judge");
    let dir = harness_project("note-int-judge");
    let held = hold_marker("note-int-judge");
    let worker_log = scratch_path("note-int-judge.worker.log");
    let judge_log = scratch_path("note-int-judge.judge.log");
    let (notes, inbox) = Notes::channel();

    let sending = std::thread::spawn({
        let held = held.clone();
        move || {
            await_path(&held, "the judge's turn never opened");
            notes.send(binding_note(Addressee::Supervisor))
        }
    });

    let provider = provider(&dir, true);
    let engine = Engine::new(
        &provider,
        Settings::new().with_session_name("note-int-judge"),
    )
    .with_notes(inbox);
    let outcome = engine
        .run(&Conversation::multi_turn(
            Skill::new(
                "demo",
                dir.to_str().unwrap(),
                format!("[[worker-log:{}]][[reply:done]]", worker_log.display()),
            ),
            "make the change",
            SimulatedUser::new(format!(
                "A reviewer. [[judge-dwell:{HOLD_MS}:{}]][[judge-log:{}]][[evaluate]]\
                 [[decide-on-redirect]]",
                held.display(),
                judge_log.display()
            ))
            .done_when("the change is made")
            .max_turns(2),
        ))
        .expect("a run whose judge a note redirected is an ordinary run");

    // The redirected turn decided to continue, so the note is answered as the
    // interruption it was rather than as a completion.
    assert_eq!(
        sending.join().unwrap(),
        Ok(Accepted::Interrupted {
            party: Party::Supervisor
        })
    );

    let judged = log(&judge_log);
    assert_eq!(judged[1], Logged::Aborted, "{judged:?}");
    assert!(!judged.contains(&Logged::Finished), "{judged:?}");
    let replacement = prompts(&judged)[1];
    assert!(replacement.contains(NOTE), "{replacement}");
    assert!(
        replacement.contains(&format!("1. {CRITERION}")),
        "{replacement}"
    );

    // The decision is the redirected turn's own, and it carries the criterion:
    // the next instruction the worker got names it.
    let instruction = format!("Meet the criterion delivered into this turn: {CRITERION}");
    let worker = log(&worker_log);
    let handed = prompts(&worker)[1];
    assert!(handed.contains(&instruction), "{handed}");
    // …with the note, framed as the supervisor's and not the worker's own task.
    assert!(
        handed.contains("## Notes delivered to the supervisor during this run"),
        "{handed}"
    );
    assert_eq!(outcome.transcript.assistant_turns(), 2);
    let delivered = engine.delivered_notes();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].delivered_to, Party::Supervisor);
}

/// Run a two-turn conversation whose first worker turn is held, send `note` once
/// it is live through `send`, and hand back the sender's answer, what the worker
/// harness logged, and the outcome.
struct HeldRun {
    answer: Result<Accepted, Undelivered>,
    worker: Vec<Logged>,
    delivered: Vec<onejudge::DeliveredNote>,
}

fn held_worker_turn(
    name: &str,
    control: bool,
    markers: impl FnOnce(&std::path::Path) -> String,
    send: impl FnOnce(&Notes, &std::path::Path) -> Result<Accepted, Undelivered> + Send + 'static,
) -> HeldRun {
    held_turn_run(name, control, false, markers, send)
}

/// [`held_worker_turn`], run through [`Engine::run_observing`] as an embedder
/// watching the run drives it — the path on which the turn's activity reaches the
/// watch, and so the one a refused redirect is retried on.
fn observed_held_worker_turn(
    name: &str,
    markers: impl FnOnce(&std::path::Path) -> String,
    send: impl FnOnce(&Notes, &std::path::Path) -> Result<Accepted, Undelivered> + Send + 'static,
) -> HeldRun {
    held_turn_run(name, true, true, markers, send)
}

fn held_turn_run(
    name: &str,
    control: bool,
    observing: bool,
    markers: impl FnOnce(&std::path::Path) -> String,
    send: impl FnOnce(&Notes, &std::path::Path) -> Result<Accepted, Undelivered> + Send + 'static,
) -> HeldRun {
    let _store = use_private_session_store(name);
    let dir = harness_project(name);
    let held = hold_marker(name);
    let worker_log = scratch_path(&format!("{name}.worker.log"));
    let (notes, inbox): (Notes, NoteInbox) = Notes::channel();
    let sending = std::thread::spawn({
        let held = held.clone();
        move || send(&notes, &held)
    });
    let provider = provider(&dir, control);
    let engine = Engine::new(&provider, Settings::new().with_session_name(name)).with_notes(inbox);
    let conversation = Conversation::multi_turn(
        Skill::new(
            "demo",
            dir.to_str().unwrap(),
            format!(
                "{}[[worker-log:{}]][[reply:done]]",
                markers(&held),
                worker_log.display()
            ),
        ),
        "make the change",
        SimulatedUser::new("A reviewer. [[evaluate]]")
            .done_when("the change is made")
            .max_turns(3),
    );
    if observing {
        engine.run_observing(&conversation, &mut |_| std::ops::ControlFlow::Continue(()))
    } else {
        engine.run(&conversation)
    }
    .expect("an ordinary run");
    HeldRun {
        answer: sending.join().unwrap(),
        worker: log(&worker_log),
        delivered: engine.delivered_notes(),
    }
}

fn dwell(held: &std::path::Path) -> String {
    format!("[[worker-dwell:{HOLD_MS}:{}]]", held.display())
}

/// The note reached the worker once its held turn ended: that turn finished, the
/// next one opened carrying the note exactly once, and nothing was interrupted.
fn assert_delivered_at_turn_end(run: &HeldRun) {
    assert_eq!(
        run.answer,
        Ok(Accepted::AtTurnEnd {
            party: Party::Worker
        })
    );
    assert!(!run.worker.contains(&Logged::Aborted), "{:?}", run.worker);
    let handed = prompts(&run.worker);
    assert!(!handed[0].contains(NOTE));
    assert_eq!(handed[1].matches(NOTE).count(), 1, "{}", handed[1]);
    assert_eq!(
        handed
            .iter()
            .map(|p| p.matches(NOTE).count())
            .sum::<usize>(),
        1,
        "{handed:?}"
    );
    assert_eq!(run.delivered.len(), 1);
    assert_eq!(run.delivered[0].delivered_to, Party::Worker);
}

#[test]
fn a_turn_end_note_waits_for_the_held_turn_to_finish() {
    let run = held_worker_turn("note-turn-end", true, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE).with_delivery(Delivery::TurnEnd))
            .map_err(Undelivered::from)?;
        // Long enough that a build which interrupted would already have done so.
        std::thread::sleep(Duration::from_millis(500));
        release(held);
        offer.wait().map_err(Undelivered::from)
    });
    assert!(run.worker.contains(&Logged::Finished), "{:?}", run.worker);
    assert_delivered_at_turn_end(&run);
}

#[test]
fn an_interrupt_note_to_a_turn_opened_without_control_waits_for_it_to_end() {
    let run = held_worker_turn("note-uncontrolled", false, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE))
            .map_err(Undelivered::from)?;
        std::thread::sleep(Duration::from_millis(500));
        release(held);
        offer.wait().map_err(Undelivered::from)
    });
    assert!(run.worker.contains(&Logged::Finished), "{:?}", run.worker);
    assert_delivered_at_turn_end(&run);
}

#[test]
fn an_interrupt_note_whose_redirect_is_refused_because_the_turn_ended_waits_for_the_next() {
    // The turn has answered and the run is still alive, its socket listening: the
    // redirect reaches oneharness and is refused, because there is no turn in
    // flight to replace. The note is handed back and delivered once the run ends.
    let run = held_worker_turn(
        "note-refused-ended",
        true,
        |held| format!("[[linger-after-result:{HOLD_MS}:{}]]", held.display()),
        |notes, held| {
            await_path(held, "the worker's turn never ended");
            let offer = notes
                .offer(Note::to(Addressee::Worker, NOTE))
                .map_err(Undelivered::from)?;
            std::thread::sleep(Duration::from_millis(500));
            release(held);
            offer.wait().map_err(Undelivered::from)
        },
    );
    assert_delivered_at_turn_end(&run);
}

#[test]
fn a_turn_end_note_withdrawn_before_the_turn_ends_is_never_delivered() {
    let run = held_worker_turn("note-withdrawn", true, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE).with_delivery(Delivery::TurnEnd))
            .map_err(Undelivered::from)?;
        std::thread::sleep(Duration::from_millis(300));
        let withdrawn = offer.withdraw();
        release(held);
        assert!(
            withdrawn.is_ok(),
            "a note not yet presented can be taken back"
        );
        // Not delivered, so there is no disposition to report: the queued answer
        // stands in for "never reached anyone" in this journey's shape.
        Ok(Accepted::Queued)
    });
    assert!(run.delivered.is_empty(), "{:?}", run.delivered);
    assert!(
        prompts(&run.worker).iter().all(|p| !p.contains(NOTE)),
        "{:?}",
        run.worker
    );
}

#[test]
fn an_interrupt_note_with_a_deadline_to_an_uncontrolled_turn_expires_untaken() {
    let run = held_worker_turn("note-deadline", false, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE))
            .map_err(Undelivered::from)?;
        let expired = offer.wait_until(Instant::now() + Duration::from_millis(500));
        // Still held: nothing has ended the turn yet.
        let still_held = !release_exists(held);
        release(held);
        assert!(matches!(expired, Err(Unanswered::Expired)), "{expired:?}");
        assert!(still_held);
        Ok(Accepted::Queued)
    });
    assert!(run.worker.contains(&Logged::Finished), "{:?}", run.worker);
    assert!(run.delivered.is_empty(), "{:?}", run.delivered);
    assert!(
        prompts(&run.worker).iter().all(|p| !p.contains(NOTE)),
        "{:?}",
        run.worker
    );
}

fn release_exists(held: &std::path::Path) -> bool {
    release_of(held).exists()
}

#[test]
fn a_refused_redirect_hands_the_note_back_and_its_deadline_still_expires_it() {
    // The held turn's socket is replaced by one nobody listens on, so the redirect
    // is refused `not_running` while the turn is still held. The note is handed
    // back untaken, its deadline passes, and it expires before the turn ends.
    let store = use_private_session_store("note-refused-deadline");
    let socket =
        oneharness_core::domain::control::socket_path(&store, "note-refused-deadline-skill")
            .expect("the store fits a socket address");
    let run = held_worker_turn("note-refused-deadline", true, dwell, move |notes, held| {
        await_path(held, "the worker's turn never opened");
        assert!(socket.exists(), "the controlled turn opened its socket");
        std::fs::remove_file(&socket).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE))
            .map_err(Undelivered::from)?;
        let expired = offer.wait_until(Instant::now() + Duration::from_millis(800));
        release(held);
        assert!(matches!(expired, Err(Unanswered::Expired)), "{expired:?}");
        Ok(Accepted::Queued)
    });
    assert!(run.worker.contains(&Logged::Finished), "{:?}", run.worker);
    assert!(!run.worker.contains(&Logged::Aborted), "{:?}", run.worker);
    assert!(run.delivered.is_empty(), "{:?}", run.delivered);
    assert!(
        prompts(&run.worker).iter().all(|p| !p.contains(NOTE)),
        "{:?}",
        run.worker
    );
}

/// A turn-end note's text, distinct from [`NOTE`] so a journey can tell which of
/// two notes a prompt carried.
const LATER: &str = "once this turn is done, also update the changelog";

/// How long a journey waits for a note to interrupt a held turn before deciding it
/// did not: far longer than a redirect takes, far shorter than [`HOLD_MS`].
const INTERRUPT_WITHIN: Duration = Duration::from_secs(5);

fn turn_end_note(text: &str) -> Note {
    Note::to(Addressee::Worker, text).with_delivery(Delivery::TurnEnd)
}

/// Offer an interrupt note and wait for it to redirect the held turn, while that
/// turn is still held: the answer, and whether nothing but the redirect could
/// have ended the hold.
fn interrupt_while_held(notes: &Notes, held: &std::path::Path) -> Result<Accepted, String> {
    let offer = notes
        .offer(Note::to(Addressee::Worker, NOTE))
        .map_err(|e| format!("{e:?}"))?;
    let answer = offer
        .wait_until(Instant::now() + INTERRUPT_WITHIN)
        .map_err(|e| format!("the interrupt note was not presented during the live turn: {e:?}"));
    assert!(
        !release_exists(held),
        "the hold was released before the interrupt was answered"
    );
    answer
}

/// The worker's held turn was aborted by the interrupt note, and the replacement
/// turn opened with it — once.
fn assert_redirected_by_the_interrupt(run: &HeldRun) {
    assert_eq!(
        run.answer,
        Ok(Accepted::Interrupted {
            party: Party::Worker
        })
    );
    assert_eq!(run.worker[1], Logged::Aborted, "{:?}", run.worker);
    assert!(!run.worker.contains(&Logged::Finished), "{:?}", run.worker);
    let handed = prompts(&run.worker);
    assert!(!handed[0].contains(NOTE), "{}", handed[0]);
    assert_eq!(handed[1].matches(NOTE).count(), 1, "{}", handed[1]);
}

#[test]
fn an_interrupt_note_queued_behind_a_turn_end_note_still_redirects_the_live_turn() {
    let run = held_worker_turn("note-behind-turn-end", true, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let later = notes
            .offer(turn_end_note(LATER))
            .map_err(Undelivered::from)?;
        // Long enough that the watch has seen the turn-end note at the head of the
        // queue before the interrupt note joins it.
        std::thread::sleep(Duration::from_millis(300));
        let interrupted = interrupt_while_held(notes, held);
        release(held);
        assert_eq!(
            later.wait().map_err(Undelivered::from)?,
            Accepted::AtTurnEnd {
                party: Party::Worker
            },
            "the turn-end note is delivered once the turn ends"
        );
        interrupted.map_err(|e| panic!("{e}"))
    });
    assert_redirected_by_the_interrupt(&run);
    // The turn-end note reached neither the held turn nor its replacement: it is
    // the next thing handed once the replacement turn ended, and only then.
    let handed = prompts(&run.worker);
    assert!(handed[..2].iter().all(|p| !p.contains(LATER)), "{handed:?}");
    assert_eq!(handed[2].matches(LATER).count(), 1, "{}", handed[2]);
    assert_eq!(
        run.delivered
            .iter()
            .map(|d| d.note.text.as_str())
            .collect::<Vec<_>>(),
        [NOTE, LATER]
    );
}

#[test]
fn an_interrupt_note_sent_after_a_turn_end_note_is_withdrawn_redirects_the_live_turn() {
    let run = held_worker_turn("note-after-withdrawal", true, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let later = notes
            .offer(turn_end_note(LATER))
            .map_err(Undelivered::from)?;
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            later.withdraw().is_ok(),
            "a turn-end note not yet presented can be taken back"
        );
        std::thread::sleep(Duration::from_millis(100));
        let interrupted = interrupt_while_held(notes, held);
        release(held);
        interrupted.map_err(|e| panic!("{e}"))
    });
    assert_redirected_by_the_interrupt(&run);
    assert!(
        prompts(&run.worker).iter().all(|p| !p.contains(LATER)),
        "{:?}",
        run.worker
    );
    assert_eq!(run.delivered.len(), 1, "{:?}", run.delivered);
    assert_eq!(run.delivered[0].note.text.as_str(), NOTE);
}

#[test]
fn a_queued_turn_end_note_stays_withdrawable_throughout_the_live_turn() {
    // Turn-end notes queued as the turn opens are withdrawn one at a time across
    // it while the watch waits on the queue, and then an interrupt note sent
    // behind the last of them still redirects the turn. Every withdrawal
    // succeeds, and none of the withdrawn notes is ever presented.
    const QUEUED: usize = 12;
    let run = held_worker_turn("note-withdrawable", true, dwell, |notes, held| {
        await_path(held, "the worker's turn never opened");
        let queued = (0..QUEUED)
            .map(|i| notes.offer(turn_end_note(&format!("{LATER} #{i}"))))
            .collect::<Result<Vec<_>, _>>()
            .map_err(Undelivered::from)?;
        for (index, offer) in queued.into_iter().enumerate() {
            std::thread::sleep(Duration::from_millis(25));
            assert!(
                offer.withdraw().is_ok(),
                "turn-end note #{index} could not be withdrawn during the live turn"
            );
        }
        let interrupted = interrupt_while_held(notes, held);
        release(held);
        interrupted.map_err(|e| panic!("{e}"))
    });
    assert_redirected_by_the_interrupt(&run);
    assert!(
        prompts(&run.worker).iter().all(|p| !p.contains(LATER)),
        "{:?}",
        run.worker
    );
    assert_eq!(run.delivered.len(), 1, "{:?}", run.delivered);
}

#[test]
fn an_interrupt_note_too_long_to_redirect_with_waits_and_does_not_stop_a_later_one() {
    // A note past the size a redirect may carry cannot open a replacement turn, so
    // it is handed back and delivered once the turn ends — and the interrupt note
    // sent after it still redirects the live turn.
    let oversized = format!(
        "{LATER}: {}",
        "the full review thread, pasted.\n"
            .repeat(oneharness_core::domain::control::MAX_REDIRECT_INPUT_CHARS / 16)
    )
    .trim_end()
    .to_string();
    let run = held_worker_turn("note-oversized", true, dwell, {
        let oversized = oversized.clone();
        move |notes, held| {
            await_path(held, "the worker's turn never opened");
            let big = notes
                .offer(Note::to(Addressee::Worker, oversized))
                .map_err(Undelivered::from)?;
            std::thread::sleep(Duration::from_millis(300));
            let interrupted = interrupt_while_held(notes, held);
            release(held);
            assert_eq!(
                big.wait().map_err(Undelivered::from)?,
                Accepted::AtTurnEnd {
                    party: Party::Worker
                }
            );
            interrupted.map_err(|e| panic!("{e}"))
        }
    });
    assert_redirected_by_the_interrupt(&run);
    let handed = prompts(&run.worker);
    assert!(handed[..2].iter().all(|p| !p.contains(LATER)), "{handed:?}");
    assert_eq!(
        handed[2].matches(oversized.as_str()).count(),
        1,
        "{}",
        &handed[2][..400.min(handed[2].len())]
    );
}

#[test]
fn an_interrupt_note_refused_during_a_live_turn_waits_and_does_not_stop_a_later_one() {
    // While the turn is held, its control socket is moved aside and a stand-in
    // answers the first redirect with oneharness's own `unsupported` refusal; the
    // real socket is then put back. The refusal says nothing about the turn having
    // ended — it is still held — so the watch hands that note back for the turn's
    // end and goes on: the interrupt note sent after it redirects the live turn.
    use oneharness_core::domain::control::{ControlReason, ControlResponse};
    use std::io::{BufRead, Write};

    const REFUSED: &str = "drop the parser change, it conflicts with main";
    let store = use_private_session_store("note-refused-live");
    let socket = oneharness_core::domain::control::socket_path(&store, "note-refused-live-skill")
        .expect("the store fits a socket address");
    let run = held_worker_turn("note-refused-live", true, dwell, move |notes, held| {
        await_path(held, "the worker's turn never opened");
        assert!(socket.exists(), "the controlled turn opened its socket");
        let aside = socket.with_extension("aside");
        std::fs::rename(&socket, &aside).unwrap();
        let stand_in = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let refused = notes
            .offer(Note::to(Addressee::Worker, REFUSED))
            .map_err(Undelivered::from)?;
        let (stream, _) = stand_in.accept().expect("the watch dialled the turn");
        let mut request = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut request)
            .unwrap();
        assert!(request.contains(REFUSED), "{request}");
        (&stream)
            .write_all(
                ControlResponse::refused("no redirect here", ControlReason::Unsupported)
                    .to_line()
                    .as_bytes(),
            )
            .unwrap();
        drop(stream);
        drop(stand_in);
        std::fs::rename(&aside, &socket).unwrap();
        let interrupted = interrupt_while_held(notes, held);
        release(held);
        assert_eq!(
            refused.wait().map_err(Undelivered::from)?,
            Accepted::AtTurnEnd {
                party: Party::Worker
            },
            "the refused note is delivered once the turn ends"
        );
        interrupted.map_err(|e| panic!("{e}"))
    });
    assert_redirected_by_the_interrupt(&run);
    // The refused note was never in front of the worker, so the redirect that
    // landed did not frame it; it is the next thing handed once the turn ended.
    let handed = prompts(&run.worker);
    assert!(
        handed[..2].iter().all(|p| !p.contains(REFUSED)),
        "{handed:?}"
    );
    assert_eq!(handed[2].matches(REFUSED).count(), 1, "{}", handed[2]);
}

/// How long a journey watches for a redirect that must *not* be attempted: far
/// longer than the watch takes to dial once it has something to try.
const QUIET: Duration = Duration::from_millis(500);

/// A held turn's control socket moved aside, and a stand-in listening at its
/// address that answers every redirect with a refusal the journey names — so a
/// journey counts each attempt the watch makes, and controls what it is told.
struct StandIn {
    listener: std::os::unix::net::UnixListener,
    socket: std::path::PathBuf,
    aside: std::path::PathBuf,
}

impl StandIn {
    fn install(socket: &std::path::Path) -> Self {
        assert!(socket.exists(), "the controlled turn opened its socket");
        let aside = socket.with_extension("aside");
        std::fs::rename(socket, &aside).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            listener,
            socket: socket.to_path_buf(),
            aside,
        }
    }

    /// Wait up to `within` for the watch to dial, refuse that redirect for
    /// `reason`, and hand back the request it carried; `None` when nothing dialled.
    fn refuse_next(
        &self,
        within: Duration,
        reason: oneharness_core::domain::control::ControlReason,
    ) -> Option<String> {
        use oneharness_core::domain::control::ControlResponse;
        self.answer_next(within, &ControlResponse::refused("not now", reason))
    }

    /// Wait up to `within` for the watch to dial, answer it with `response`, and
    /// hand back the request it carried; `None` when nothing dialled.
    fn answer_next(
        &self,
        within: Duration,
        response: &oneharness_core::domain::control::ControlResponse,
    ) -> Option<String> {
        use std::io::{BufRead, Write};
        let deadline = Instant::now() + within;
        let stream = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("the stand-in could not accept: {e}"),
            }
        };
        // Accepted sockets inherit the listener's non-blocking mode on macOS.
        stream.set_nonblocking(false).unwrap();
        let mut request = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut request)
            .unwrap();
        (&stream).write_all(response.to_line().as_bytes()).unwrap();
        Some(request)
    }

    /// Put the turn's real socket back.
    fn restore(self) {
        drop(self.listener);
        std::fs::rename(&self.aside, &self.socket).unwrap();
    }
}

/// The `[[worker-pulse:…]]` path for `name`, cleared of an earlier run.
fn pulse_path(name: &str) -> std::path::PathBuf {
    let pulse = scratch_path(&format!("{name}.pulse"));
    for k in 1..=4 {
        let _ = std::fs::remove_file(pulse_file(&pulse, k));
    }
    pulse
}

fn pulse_file(pulse: &std::path::Path, k: usize) -> std::path::PathBuf {
    let mut name = pulse.as_os_str().to_owned();
    name.push(format!(".{k}"));
    std::path::PathBuf::from(name)
}

/// Have the held turn show its `k`th activity: one tool call and its result.
fn pulse(pulse: &std::path::Path, k: usize) {
    std::fs::write(pulse_file(pulse, k), b"go\n").unwrap();
}

fn dwell_with_pulses(pulse: &std::path::Path) -> impl FnOnce(&std::path::Path) -> String {
    let pulse = pulse.to_path_buf();
    move |held| format!("{}[[worker-pulse:{}]]", dwell(held), pulse.display())
}

#[test]
fn an_interrupt_note_refused_for_a_passing_reason_is_retried_at_each_new_activity_until_it_redirects_the_turn(
) {
    // While the turn is held, its socket is replaced by a stand-in that refuses
    // every redirect the way oneharness refuses one whose aborted turn did not
    // end in time (`not_running`) or that raced a turn boundary
    // (`no_active_turn`). The note is retried at each new activity of the turn,
    // and only then; once the real socket is back, the next activity's retry
    // redirects the same, still-held turn.
    use oneharness_core::domain::control::ControlReason;
    let name = "note-retried";
    let store = use_private_session_store(name);
    let socket = oneharness_core::domain::control::socket_path(&store, "note-retried-skill")
        .expect("the store fits a socket address");
    let pulses = pulse_path(name);
    let run = observed_held_worker_turn(name, dwell_with_pulses(&pulses), move |notes, held| {
        await_path(held, "the worker's turn never opened");
        let stand_in = StandIn::install(&socket);
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE))
            .map_err(Undelivered::from)?;
        let first = stand_in
            .refuse_next(INTERRUPT_WITHIN, ControlReason::NotRunning)
            .expect("the note was offered to the live turn");
        assert!(first.contains(NOTE), "{first}");
        assert!(
            stand_in
                .refuse_next(QUIET, ControlReason::NotRunning)
                .is_none(),
            "retried before the turn showed any new activity"
        );
        pulse(&pulses, 1);
        let second = stand_in
            .refuse_next(INTERRUPT_WITHIN, ControlReason::NoActiveTurn)
            .expect("a refused note was not retried at the turn's next activity");
        assert!(second.contains(NOTE), "{second}");
        assert!(
            stand_in
                .refuse_next(QUIET, ControlReason::NotRunning)
                .is_none(),
            "retried again before the turn showed any new activity"
        );
        stand_in.restore();
        pulse(&pulses, 2);
        let answer = offer
            .wait_until(Instant::now() + INTERRUPT_WITHIN)
            .map_err(|e| format!("the retried note never redirected the live turn: {e:?}"));
        let still_held = !release_exists(held);
        release(held);
        assert!(still_held, "the hold was released before the redirect");
        answer.map_err(|e| panic!("{e}"))
    });
    // The very turn that was held is the one redirected: it was aborted, never
    // finished, and its replacement opened with the note — once.
    assert_redirected_by_the_interrupt(&run);
    assert_eq!(run.delivered.len(), 1, "{:?}", run.delivered);
    assert_eq!(run.delivered[0].note.text.as_str(), NOTE);
}

#[test]
fn an_interrupt_note_withdrawn_while_it_waits_to_be_retried_is_never_offered_again() {
    use oneharness_core::domain::control::ControlReason;
    const WITHDRAWN: &str = "hold off on the migration until the schema review";
    let name = "note-retry-withdrawn";
    let store = use_private_session_store(name);
    let socket =
        oneharness_core::domain::control::socket_path(&store, "note-retry-withdrawn-skill")
            .expect("the store fits a socket address");
    let pulses = pulse_path(name);
    let run = observed_held_worker_turn(name, dwell_with_pulses(&pulses), move |notes, held| {
        await_path(held, "the worker's turn never opened");
        let stand_in = StandIn::install(&socket);
        let offer = notes
            .offer(Note::to(Addressee::Worker, WITHDRAWN))
            .map_err(Undelivered::from)?;
        stand_in
            .refuse_next(INTERRUPT_WITHIN, ControlReason::NotRunning)
            .expect("the note was offered to the live turn");
        // The watch hands the note back once it has read the refusal; from then
        // until the turn's next activity it waits untaken, and can be withdrawn.
        let mut offer = offer;
        let until = Instant::now() + INTERRUPT_WITHIN;
        while let Err(taken) = offer.withdraw() {
            assert!(
                Instant::now() < until,
                "a note waiting to be retried could not be taken back"
            );
            std::thread::sleep(Duration::from_millis(10));
            offer = taken;
        }
        pulse(&pulses, 1);
        assert!(
            stand_in
                .refuse_next(QUIET, ControlReason::NotRunning)
                .is_none(),
            "a withdrawn note was offered again"
        );
        stand_in.restore();
        let interrupted = interrupt_while_held(notes, held);
        release(held);
        interrupted.map_err(|e| panic!("{e}"))
    });
    assert_redirected_by_the_interrupt(&run);
    assert!(
        prompts(&run.worker).iter().all(|p| !p.contains(WITHDRAWN)),
        "{:?}",
        run.worker
    );
    assert_eq!(run.delivered.len(), 1, "{:?}", run.delivered);
    assert_eq!(run.delivered[0].note.text.as_str(), NOTE);
}

/// A note whose redirect `response` answered, for a reason nothing within the
/// turn will change, is not offered again however much the turn does afterwards:
/// it waits for the turn's end.
fn not_retried_at_later_activity(
    name: &str,
    response: oneharness_core::domain::control::ControlResponse,
) {
    let store = use_private_session_store(name);
    let socket = oneharness_core::domain::control::socket_path(&store, &format!("{name}-skill"))
        .expect("the store fits a socket address");
    let pulses = pulse_path(name);
    let run = observed_held_worker_turn(name, dwell_with_pulses(&pulses), move |notes, held| {
        await_path(held, "the worker's turn never opened");
        let stand_in = StandIn::install(&socket);
        let offer = notes
            .offer(Note::to(Addressee::Worker, NOTE))
            .map_err(Undelivered::from)?;
        stand_in
            .answer_next(INTERRUPT_WITHIN, &response)
            .expect("the note was offered to the live turn");
        for k in 1..=2 {
            pulse(&pulses, k);
            assert!(
                stand_in.answer_next(QUIET, &response).is_none(),
                "redirected again at activity {k} after {response:?}"
            );
        }
        stand_in.restore();
        release(held);
        offer.wait().map_err(Undelivered::from)
    });
    assert!(run.worker.contains(&Logged::Finished), "{:?}", run.worker);
    assert_delivered_at_turn_end(&run);
}

#[test]
fn an_interrupt_note_refused_as_unsupported_is_not_retried_at_later_activity() {
    use oneharness_core::domain::control::{ControlReason, ControlResponse};
    not_retried_at_later_activity(
        "note-unsupported-once",
        ControlResponse::refused("no redirect here", ControlReason::Unsupported),
    );
}

#[test]
fn an_interrupt_note_served_without_a_replacement_turn_is_not_retried_at_later_activity() {
    // The abort was served but no replacement turn opened with the note: another
    // attempt would abort the turn again for nothing.
    use oneharness_core::domain::control::{ControlResponse, ControlShape};
    not_retried_at_later_activity(
        "note-served-unredirected",
        ControlResponse::served(ControlShape::ClaudeControlRequest),
    );
}
