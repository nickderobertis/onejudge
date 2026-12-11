//! `onejudge-scripted-command` — the commands a journey hands a provider where it
//! would otherwise write a shell script, so the same journey runs on Windows,
//! where a `#!/bin/sh` file with mode `0o755` is not a program.
//!
//! The first argument names the role; the rest are that role's:
//!
//! * `judge BASE SAY MODE` — a command judge speaking `docs/protocol.md`. It
//!   touches `BASE.started`, writes the environment it was started with to
//!   `BASE.env` (`NAME=value` lines), appends the one request it reads to
//!   `BASE.requests`, prints `SAY-stderr` on stderr, and answers by `MODE`:
//!   * `continue-once` — `completion:false` with `SAY-message` on its first
//!     `supervisor` request, `completion:true` after;
//!   * `complete` — `completion:true`;
//!   * `continue` — `completion:false` with `SAY-message`, every time;
//!   * `no-instruction` — `completion:false` with a reason and no message;
//!   * `exit` — print `SAY-stdout`, then exit 3;
//!   * `malformed` — an answer that is not the protocol's.
//!
//!   Its `judge` answer passes and its `assess` answer is prose, each in words of
//!   its own (`SAY-verdict-reason`, `SAY-assessment`).
//! * `mark MARKER PROGRAM [ARGS…]` — touch `MARKER`, then run `PROGRAM ARGS…` on
//!   this process's own streams and exit as it did: a stand-in command that
//!   leaves a trace the moment it is started.
//! * `take-key KEY REASON` — a command judge that removes `KEY` as it reads its
//!   request, then answers `completion:true` with `REASON`: the domain's key
//!   taken away while the conversation is running.
//!
//! Lives in the `publish = false` `onejudge-test-doubles` crate; never shipped to a
//! consumer.

use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["judge", base, say, mode] => judge(base, say, Mode::parse(mode)),
        ["mark", marker, program, rest @ ..] => mark(marker, program, rest),
        ["take-key", key, reason] => take_key(key, reason),
        _ => fail(&format!(
            "usage: judge BASE SAY MODE | mark MARKER PROGRAM [ARGS…] | take-key KEY REASON; \
             got {args:?}"
        )),
    }
}

/// A failure of the double itself: on stderr, exit 2.
fn fail(why: &str) -> ! {
    eprintln!("onejudge-scripted-command: {why}");
    std::process::exit(2);
}

/// The one request line on stdin, without its line ending.
fn request() -> String {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .unwrap_or_else(|e| fail(&format!("could not read the request: {e}")));
    line.trim_end_matches(['\r', '\n']).to_string()
}

/// How the command judge answers a `supervisor` request; see the module docs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    ContinueOnce,
    Complete,
    Continue,
    NoInstruction,
    Exit,
    Malformed,
}

impl Mode {
    fn parse(mode: &str) -> Self {
        match mode {
            "continue-once" => Self::ContinueOnce,
            "complete" => Self::Complete,
            "continue" => Self::Continue,
            "no-instruction" => Self::NoInstruction,
            "exit" => Self::Exit,
            "malformed" => Self::Malformed,
            other => fail(&format!("unknown judge mode `{other}`")),
        }
    }
}

/// The operation a `docs/protocol.md` request frame asks for.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Op {
    Supervisor,
    Judge,
    Assess,
    /// `respond` or `user`, which a judge is never handed.
    #[serde(other)]
    Other,
}

/// The part of a request frame this double reads. Every other member is
/// allowed through, as a command must allow them.
#[derive(Deserialize)]
struct Frame {
    op: Op,
}

/// The operation `line` asks for, refusing a line that is not a request frame.
fn op(line: &str) -> Op {
    serde_json::from_str::<Frame>(line)
        .unwrap_or_else(|e| fail(&format!("not a request frame ({e}): {line}")))
        .op
}

/// `value` as the one answer line on stdout.
fn answer(value: &serde_json::Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}")
        .and_then(|()| out.flush())
        .unwrap_or_else(|e| fail(&format!("could not answer: {e}")));
}

fn write(path: &PathBuf, text: &str) {
    std::fs::write(path, text)
        .unwrap_or_else(|e| fail(&format!("could not write {}: {e}", path.display())));
}

fn judge(base: &str, say: &str, mode: Mode) {
    let file = |suffix: &str| PathBuf::from(format!("{base}.{suffix}"));
    let said = |what: &str| format!("{say}-{what}");
    write(&file("started"), "");
    let env: String = std::env::vars_os()
        .map(|(name, value)| format!("{}={}\n", name.to_string_lossy(), value.to_string_lossy()))
        .collect();
    write(&file("env"), &env);
    let request = request();
    let requests = file("requests");
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&requests)
        .unwrap_or_else(|e| fail(&format!("could not open {}: {e}", requests.display())));
    writeln!(log, "{request}").unwrap_or_else(|e| fail(&format!("could not log the request: {e}")));
    drop(log);
    eprintln!("{}", said("stderr"));

    let continuing =
        || json!({"completion": false, "message": said("message"), "reason": said("reason")});
    let done = || json!({"completion": true, "reason": said("done-reason")});
    let op = op(&request);
    if op == Op::Supervisor {
        let asked = std::fs::read_to_string(&requests)
            .unwrap_or_else(|e| fail(&format!("could not read {}: {e}", requests.display())))
            .lines()
            .filter(|line| self::op(line) == Op::Supervisor)
            .count();
        let reply = match mode {
            Mode::Exit => {
                println!("{}", said("stdout"));
                std::process::exit(3);
            }
            Mode::Malformed => json!(said("malformed-answer")),
            Mode::NoInstruction => json!({"completion": false, "reason": said("settle-reason")}),
            Mode::Continue => continuing(),
            Mode::ContinueOnce if asked <= 1 => continuing(),
            Mode::ContinueOnce | Mode::Complete => done(),
        };
        // `malformed` is bare words, not a JSON string.
        match reply.as_str() {
            Some(words) => println!("{words}"),
            None => answer(&reply),
        }
    } else if op == Op::Judge {
        answer(&json!({"value": true, "reason": said("verdict-reason")}));
    } else if op == Op::Assess {
        answer(&json!({"text": said("assessment")}));
    } else {
        answer(&json!({"message": "next", "stop": false}));
    }
}

fn mark(marker: &str, program: &str, rest: &[&str]) {
    write(&PathBuf::from(marker), "");
    let status = std::process::Command::new(program)
        .args(rest)
        .status()
        .unwrap_or_else(|e| fail(&format!("could not run {program}: {e}")));
    std::process::exit(status.code().unwrap_or(1));
}

fn take_key(key: &str, reason: &str) {
    op(&request());
    match std::fs::remove_file(key) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => fail(&format!("could not remove {key}: {e}")),
    }
    answer(&json!({"completion": true, "reason": reason}));
}
