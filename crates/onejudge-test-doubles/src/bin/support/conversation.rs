//! The fake harness's **filed conversations**: what `oneharness session context`
//! reads and what Claude Code's `/compact` forks, so a journey about compacting
//! an idle conversation has a real conversation on disk to compact.
//!
//! Opt-in, and steered by the environment as the double's other behaviours are:
//!
//! | variable | what it does |
//! | --- | --- |
//! | `ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS=1` | file each claude-code turn by directory under `CLAUDE_CONFIG_DIR`, as Claude Code does, under a token of its own (or the one `--resume` names) |
//! | `ONEJUDGE_FAKE_HARNESS_CONTEXT_TOKENS=<n>\|none` | the context size each filed turn records (default [`DEFAULT_CONTEXT_TOKENS`]); `none` records no usage, so the size reads as unknown |
//! | `ONEJUDGE_FAKE_HARNESS_COMPACT=fail` | refuse a `/compact`, reporting a failed compaction and filing nothing |
//! | `ONEJUDGE_FAKE_HARNESS_COMPACT=hold:<PATH>` | the gate: write this process's pid to `PATH`, then hold the compaction open until `PATH.release` exists — so a journey can cancel one in flight |
//! | `ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG=<path>` | append one JSON line per filed turn and per compaction: whose (`who`), which side, the token resumed and the token it ran under |
//! | `ONEJUDGE_FAKE_HARNESS_WHO=<name>` | the `who` a log line carries — set in a config's variant `env`, so two judges' lines read apart |
//!
//! `CLAUDE_CONFIG_DIR` alone is no opt-in: a suite run from inside Claude Code
//! inherits the operator's own, and filing is a write into it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// The context size a filed turn records when the journey names none.
pub const DEFAULT_CONTEXT_TOKENS: u64 = 1000;

/// How long the compaction gate holds before giving up on its own: far past any
/// journey, bounded so a test bug cannot leave the double running on a host.
const HOLD_LIMIT: Duration = Duration::from_secs(60);

/// One launch's conversation: the token it runs under, the one it resumed, and
/// the transcript it is filed in.
pub struct Conversation {
    /// The native session id this launch runs under.
    pub token: String,
    resumed: Option<String>,
    transcript: PathBuf,
}

impl Conversation {
    /// This launch's conversation, `None` when the journey did not opt in.
    ///
    /// # Errors
    /// When the token `--resume` names cannot name a transcript file.
    pub fn open(args: &[String]) -> Result<Option<Self>, String> {
        let Some(project) = project_dir() else {
            return Ok(None);
        };
        let resumed = flag(args, "--resume").map(file_token).transpose()?;
        let token = resumed.clone().unwrap_or_else(mint_token);
        Ok(Some(Self {
            transcript: project.join(format!("{token}.jsonl")),
            token,
            resumed,
        }))
    }

    /// Append one exchange — the prompt and the answer — to the transcript, and
    /// one line to the conversation log naming `side`.
    ///
    /// # Errors
    /// When the transcript cannot be written or the size is malformed.
    pub fn file_turn(&self, side: &str, prompt: &str, answer: &str) -> Result<(), String> {
        let mut usage = json!({"output_tokens": 5});
        if let Some(tokens) = context_tokens()? {
            usage["input_tokens"] = json!(tokens);
            usage["cache_read_input_tokens"] = json!(0);
            usage["cache_creation_input_tokens"] = json!(0);
        }
        append_lines(
            &self.transcript,
            &[
                json!({"type": "user", "sessionId": self.token,
                       "message": {"role": "user", "content": prompt}}),
                json!({"type": "assistant", "sessionId": self.token,
                       "message": {"model": "fake-model", "role": "assistant",
                                   "content": [{"type": "text", "text": answer}],
                                   "usage": usage}}),
            ],
        )?;
        log(&json!({
            "who": who(),
            "side": side,
            "resumed": self.resumed,
            "token": self.token,
        }));
        Ok(())
    }
}

/// Whether `args` are oneharness's `/compact` of a fork: `-p /compact` with
/// `--fork-session`, as its compaction translation builds them.
pub fn is_compaction(args: &[String]) -> bool {
    flag(args, "-p").as_deref() == Some("/compact") && args.iter().any(|a| a == "--fork-session")
}

/// Claude Code's `/compact` of the conversation `--resume` names, on a fork: the
/// fork's transcript is the original's, a `compact_boundary`, and one assistant
/// line at a tenth of the size, and the stream reports the sizes the way Claude
/// Code's does (`compact_metadata`, `compact_result`) under the fork's token.
/// Returns the exit code.
pub fn compact(args: &[String], emit: impl Fn(&str)) -> i32 {
    let (Some(project), Some(Ok(token))) = (project_dir(), flag(args, "--resume").map(file_token))
    else {
        eprintln!(
            "fake-harness: a /compact needs ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS=1, \
             CLAUDE_CONFIG_DIR and --resume"
        );
        return 1;
    };
    let fork = mint_token();
    log(&json!({"who": who(), "side": "compact", "resumed": token, "token": fork}));
    let original = project.join(format!("{token}.jsonl"));
    let Ok(transcript) = std::fs::read_to_string(&original) else {
        eprintln!("fake-harness: no conversation at {}", original.display());
        return 1;
    };
    let emit_json = |value: &Value| emit(&value.to_string());
    emit_json(&json!({"type": "system", "subtype": "init", "session_id": fork}));
    let steer = std::env::var("ONEJUDGE_FAKE_HARNESS_COMPACT").unwrap_or_default();
    if steer == "fail" {
        emit_json(&json!({
            "type": "result", "subtype": "success", "result": "", "session_id": fork,
            "compact_result": "failed",
            "compact_error": "the stand-in was told to refuse this compaction",
        }));
        eprintln!("fake-harness: the stand-in was told to refuse this compaction");
        return 1;
    }
    if let Some(gate) = steer.strip_prefix("hold:") {
        hold(Path::new(gate));
    }
    let before = transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| line.pointer("/message/usage/input_tokens")?.as_u64())
        .next_back()
        .unwrap_or(0);
    let after = (before / 10).max(1);
    let mut filed = transcript;
    for line in [
        json!({"type": "system", "subtype": "compact_boundary", "sessionId": fork}),
        json!({"type": "assistant", "sessionId": fork,
               "message": {"model": "fake-model", "role": "assistant",
                           "content": [{"type": "text", "text": "summary"}],
                           "usage": {"input_tokens": after, "output_tokens": 5,
                                     "cache_read_input_tokens": 0,
                                     "cache_creation_input_tokens": 0}}}),
    ] {
        filed.push_str(&line.to_string());
        filed.push('\n');
    }
    if let Err(err) = std::fs::write(project.join(format!("{fork}.jsonl")), filed) {
        eprintln!("fake-harness: cannot file the compacted fork: {err}");
        return 1;
    }
    emit_json(&json!({
        "type": "system", "subtype": "compact_boundary", "session_id": fork,
        "compact_metadata": {"pre_tokens": before, "post_tokens": after},
    }));
    emit_json(&json!({
        "type": "result", "subtype": "success", "result": "", "session_id": fork,
        "compact_result": "success",
        "usage": {"input_tokens": 3, "output_tokens": 2},
    }));
    0
}

/// The gate: publish this process's pid at `gate`, then hold until
/// `<gate>.release` exists (or [`HOLD_LIMIT`] passes).
fn hold(gate: &Path) {
    let staging = PathBuf::from(format!("{}.partial", gate.display()));
    let published = std::fs::write(&staging, std::process::id().to_string())
        .and_then(|()| std::fs::rename(&staging, gate));
    if let Err(err) = published {
        eprintln!(
            "fake-harness: cannot publish the gate {}: {err}",
            gate.display()
        );
        return;
    }
    let release = PathBuf::from(format!("{}.release", gate.display()));
    let deadline = Instant::now() + HOLD_LIMIT;
    while !release.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The directory this launch's conversations are filed in, when the journey
/// opted in and `CLAUDE_CONFIG_DIR` names a store: Claude Code's spelling of the
/// directory the launch runs in — every character that is not an ASCII letter
/// or digit a `-`, one per UTF-16 unit — under the store's `projects/`.
fn project_dir() -> Option<PathBuf> {
    if std::env::var("ONEJUDGE_FAKE_HARNESS_FILE_CONVERSATIONS").as_deref() != Ok("1") {
        return None;
    }
    let store = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty())?;
    let cwd = std::env::current_dir().ok()?;
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    let mut name = String::new();
    for ch in cwd.display().to_string().chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch);
        } else {
            name.extend(std::iter::repeat_n('-', ch.len_utf16()));
        }
    }
    Some(PathBuf::from(store).join("projects").join(name))
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
}

/// `token`, when it is one plain file name, so joining it under the store
/// cannot reach outside it.
fn file_token(token: String) -> Result<String, String> {
    let plain = !token.is_empty()
        && token != "."
        && token != ".."
        && !token.contains(['/', '\\'])
        && Path::new(&token).is_relative();
    if plain {
        Ok(token)
    } else {
        Err(format!("--resume {token:?} names no conversation file"))
    }
}

/// A token no other conversation of this host has: the process and the clock.
fn mint_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("fake-{}-{nanos}", std::process::id())
}

/// `ONEJUDGE_FAKE_HARNESS_CONTEXT_TOKENS`, read: the size a filed turn records,
/// or `None` for a turn that records no usage at all.
fn context_tokens() -> Result<Option<u64>, String> {
    match std::env::var("ONEJUDGE_FAKE_HARNESS_CONTEXT_TOKENS").as_deref() {
        Err(_) => Ok(Some(DEFAULT_CONTEXT_TOKENS)),
        Ok("none") => Ok(None),
        Ok(raw) => raw.parse().map(Some).map_err(|_| {
            format!(
                "ONEJUDGE_FAKE_HARNESS_CONTEXT_TOKENS must be a token count or `none`, got {raw:?}"
            )
        }),
    }
}

fn who() -> Option<String> {
    std::env::var("ONEJUDGE_FAKE_HARNESS_WHO").ok()
}

/// Append `lines` to `path` as NDJSON in one write, creating what holds it.
fn append_lines(path: &Path, lines: &[Value]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|err| format!("cannot file the conversation at {}: {err}", path.display()))
}

/// Append one line to `ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG`, when named.
fn log(line: &Value) {
    let Some(path) =
        std::env::var_os("ONEJUDGE_FAKE_HARNESS_CONVERSATION_LOG").filter(|path| !path.is_empty())
    else {
        return;
    };
    let _ = append_lines(Path::new(&path), std::slice::from_ref(line));
}
