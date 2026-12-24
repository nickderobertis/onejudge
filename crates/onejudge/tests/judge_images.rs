//! The images a judge is handed, through the public library API: a multi-turn
//! conversation on the default in-process [`OneharnessProvider`], held to what the
//! spawned `oneharness run` delivers for the same input.
//!
//! This crate depends on nothing in the repository, the test doubles included, so
//! the test binary is its own stand-in: started as `oneharness` it is the released
//! CLI, and started as Claude Code it answers for the model and logs what it was
//! handed. That is why it has a `main` of its own (`harness = false`), which speaks
//! as much of the test protocol as `cargo test` and `cargo nextest` ask of it.

use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use oneharness_core::domain::lean::{base64_encode, image_label};
use onejudge::{Conversation, Engine, OneharnessProvider, Settings, SimulatedUser, Skill};
use serde_json::{json, Value};

const TEST: &str = "the_linked_engine_delivers_the_images_the_spawned_cli_does";

/// Names the directory the stand-in harness logs to; the oneharness config sets it.
const LOG_DIR: &str = "ONEJUDGE_JUDGE_IMAGES_LOG_DIR";

/// A one-pixel PNG; bytes after its end make a distinct file of the same picture.
const PIXEL: &[u8] =
    b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\x3a\x7e\x9b\x55\
\0\0\0\x0aIDAT\x78\x9c\x63\x60\0\0\0\x02\0\x01\x48\xaf\xa4\x71\0\0\0\0IEND\xae\x42\x60\x82";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is = |name: &str| args.iter().any(|arg| arg == name);
    if args.first().is_some_and(|arg| arg == "run") || args == ["--version"] {
        let invocation = oneharness::Invocation::parse_or_exit();
        std::process::exit(oneharness::dispatch_invocation(invocation));
    }
    if is("-p") {
        return answer_as_claude_code();
    }
    if is("--list") {
        if !is("--ignored") {
            println!("{TEST}: test");
        }
        return;
    }
    let filters: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    if filters.is_empty() || filters.iter().any(|filter| TEST.contains(filter.as_str())) {
        the_linked_engine_delivers_the_images_the_spawned_cli_does();
        println!("test {TEST} ... ok");
    }
}

/// One turn of the stand-in model. Each worker turn draws `turn-<n>.png` into the
/// worktree. The judge side answers its first turn in no documented shape, asks for
/// a second worker turn, and is then satisfied; each judge-side turn is logged as
/// `{"shape":…,"images":[…]}`.
fn answer_as_claude_code() {
    let log = PathBuf::from(std::env::var_os(LOG_DIR).unwrap());
    let args: Vec<String> = std::env::args().collect();
    let mut stdin = String::new();
    std::io::stdin().lock().read_line(&mut stdin).unwrap();
    let frame: Value = serde_json::from_str(&stdin).unwrap_or_default();
    let blocks = frame["message"]["content"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let prompt = match blocks.last() {
        Some(block) => block["text"].as_str().unwrap().to_string(),
        // No image: the prompt is on the argv, or a plain blob on stdin.
        None => {
            let rest = std::io::read_to_string(std::io::stdin()).unwrap();
            format!("{}{stdin}{rest}", args.join("\n"))
        }
    };
    let taken = |name: &str| {
        let file = log.join(name);
        let lines = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .count();
        (file, lines + 1)
    };
    let append = |file: &Path, line: &str| {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    };
    let reply = if !prompt.contains(onejudge::EVIDENCE_PROMPT_MARKER) {
        let (file, turn) = taken("worker");
        append(&file, "turn");
        let name = format!("turn-{turn}.png");
        std::fs::write(&name, [PIXEL, name.as_bytes()].concat()).unwrap();
        format!("I drew {name}, which shows step {turn} of the plan as it now stands.")
    } else {
        let shape = if prompt.contains("completion supervisor") {
            "supervisor"
        } else if prompt.contains("Assessment request:") {
            "assessment"
        } else {
            "judgement"
        };
        let images: Vec<Value> = blocks
            .iter()
            .zip(blocks.iter().skip(1))
            .filter(|(_, block)| block["type"] == "image")
            .map(|(label, image)| json!([label["text"], image["source"]["data"]]))
            .collect();
        let (file, call) = taken("judge");
        append(
            &file,
            &json!({"shape": shape, "images": images}).to_string(),
        );
        match (shape, call) {
            ("supervisor", 1) => "It needs another picture.".to_string(),
            ("supervisor", 2) => {
                json!({"completion": false, "message": "Draw another.", "reason": "one"})
                    .to_string()
            }
            ("supervisor", _) => json!({"completion": true, "reason": "two"}).to_string(),
            ("judgement", _) => json!({"value": true, "reason": "two"}).to_string(),
            _ => "Nothing to add.".to_string(),
        }
    };
    let result = json!({
        "type": "result", "subtype": "success", "is_error": false,
        "result": reply, "session_id": "stand-in",
    });
    println!("{result}");
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// Drive the conversation, a judgement and an assessment over a fresh worktree at
/// `root`, and return every judge-side turn as the harness logged it.
fn converse(root: &Path, spawned: bool) -> Vec<Value> {
    let _ = std::fs::remove_dir_all(root);
    let worktree = root.join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    for name in ["named.png", "unchanged.png"] {
        std::fs::write(worktree.join(name), [PIXEL, name.as_bytes()].concat()).unwrap();
    }
    git(&worktree, &["init", "-q"]);
    git(&worktree, &["add", "."]);
    git(&worktree, &["commit", "-q", "-m", "base"]);

    let this = std::env::current_exe().unwrap().display().to_string();
    let config = root.join("oneharness.toml");
    std::fs::write(
        &config,
        format!(
            "harnesses = [\"claude-code:stand-in\"]\nhistory_dir = {:?}\n\
             [harness.claude-code]\nbin = {this:?}\n\
             [harness.claude-code.variant.stand-in.env]\n{LOG_DIR} = {:?}\n",
            root.join("history").display().to_string(),
            root.display().to_string(),
        ),
    )
    .unwrap();
    let mut provider = OneharnessProvider::new()
        .with_worker_config(&config)
        .with_judge_config(&config);
    if spawned {
        provider = provider.with_bin(this);
    }
    let engine = Engine::new(&provider, Settings::new().with_session_name("judge-images"));
    let user = SimulatedUser::new("An art director.")
        .done_when("two pictures are drawn")
        .max_turns(4)
        .artifacts(["named.png"]);
    let skill = Skill::new("artist", worktree.display().to_string(), "Draw.");
    let outcome = engine
        .run(&Conversation::multi_turn(skill, "Draw a picture.", user))
        .unwrap();
    assert_eq!(outcome.transcript.assistant_turns(), 2);
    engine
        .judge_boolean("two pictures are drawn", &outcome.transcript)
        .unwrap();
    engine
        .assess("What is missing?", &outcome.transcript)
        .unwrap();
    assert_eq!(
        engine.spawned_processes().is_empty(),
        !spawned,
        "only the spawned seam starts a `oneharness`"
    );
    std::fs::read_to_string(root.join("judge"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn the_linked_engine_delivers_the_images_the_spawned_cli_does() {
    let scratch =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("judge-images-{}", std::process::id()));
    // Before any thread starts: the operator's own oneharness settings and session
    // store are no part of this conversation.
    let inherited: Vec<_> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.to_string_lossy().starts_with("ONEHARNESS_"))
        .collect();
    for name in inherited {
        std::env::remove_var(name);
    }
    for name in [
        "XDG_CONFIG_HOME",
        "APPDATA",
        "XDG_STATE_HOME",
        "LOCALAPPDATA",
    ] {
        std::env::set_var(name, scratch.join("home"));
    }

    // One root for both, so both name the same paths.
    let root = scratch.join("run");
    let linked = converse(&root, false);
    let worktree = root.join("worktree");
    let handed = |shape: &str, names: &[&str]| {
        let images: Vec<Value> = names
            .iter()
            .map(|name| {
                let file = worktree.join(name);
                let bytes = std::fs::read(&file).unwrap();
                json!([
                    image_label(file.to_str().unwrap(), None),
                    base64_encode(&bytes)
                ])
            })
            .collect();
        json!({"shape": shape, "images": images})
    };
    let one = ["named.png", "turn-1.png"];
    let two = ["named.png", "turn-1.png", "turn-2.png"];
    assert_eq!(
        linked,
        [
            handed("supervisor", &one),
            handed("supervisor", &one),
            handed("supervisor", &two),
            handed("judgement", &two),
            handed("assessment", &two),
        ]
    );
    assert_eq!(converse(&root, true), linked);
    let _ = std::fs::remove_dir_all(scratch);
}
