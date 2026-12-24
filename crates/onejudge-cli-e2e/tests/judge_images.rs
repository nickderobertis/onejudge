//! The images a judge is handed, over whole `onejudge run` conversations: the
//! built binary spawned over a Git worktree the worker really changes, its judge
//! reached through the released `oneharness` CLI (or the linked engine), and only
//! the model doubled — `onejudge-fake-harness`, whose log is what the provider
//! received.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use onejudge_test_doubles::{self as doubles, support};

onejudge_test_doubles::isolate_oneharness_environment!();

/// How a journey's judge reaches its harness.
#[derive(Clone, Copy)]
enum Seam {
    /// The released `oneharness` CLI, spawned.
    Spawned,
    /// The engine onejudge links.
    InProcess,
}

/// One judge-side call as the stand-in provider received it.
struct Call {
    /// `supervisor`, `judgement` or `assessment`.
    shape: &'static str,
    prompt: String,
    images: Vec<serde_json::Value>,
}

/// One conversation: a Git worktree with a base commit, and beside it each
/// party's oneharness config, the judge's script and every log a double writes.
struct Journey {
    root: PathBuf,
    worktree: PathBuf,
}

impl Journey {
    /// A worktree whose base commit holds `plan.md`, a `.gitignore` for
    /// `ignored/`, and the image `images/before.png`; `ignored/shot.png` lies
    /// beside them untracked.
    fn new(name: &str) -> Self {
        let root = support::scratch_path(name);
        let _ = std::fs::remove_dir_all(&root);
        let worktree = root.join("worktree");
        for dir in ["images", "ignored"] {
            std::fs::create_dir_all(worktree.join(dir)).unwrap();
        }
        std::fs::create_dir_all(root.join("config-home")).unwrap();
        let journey = Self { root, worktree };
        journey.write("plan.md", b"# Rollout plan\n");
        journey.write(".gitignore", b"/ignored/\n");
        journey.write("images/before.png", &support::png("before"));
        journey.write("ignored/shot.png", &support::png("ignored"));
        support::git(&journey.worktree, &["init", "-q"]);
        support::git(&journey.worktree, &["add", "."]);
        support::git(&journey.worktree, &["commit", "-q", "-m", "base"]);
        journey
    }

    /// Write `content` to `file` under the worktree.
    fn write(&self, file: &str, content: &[u8]) {
        std::fs::write(self.worktree.join(file), content).unwrap();
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).display().to_string()
    }

    /// The oneharness config of `who`, whose judge-side turns answer
    /// `<who>.script` line by line.
    fn harness_config(&self, who: &str) {
        std::fs::write(
            self.root.join(format!("{who}.toml")),
            format!(
                "harnesses = [\"claude-code:pinned\"]\nhistory_dir = {:?}\n\n\
                 [harness.claude-code]\nbin = {:?}\n\
                 [harness.claude-code.variant.pinned.env]\n\
                 ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER = {:?}\n\
                 ONEJUDGE_FAKE_HARNESS_PROMPT_LOG = {:?}\n",
                self.path("history"),
                doubles::fake_harness(),
                format!("script:{}", self.path(&format!("{who}.script"))),
                self.path(&format!("{who}.jsonl")),
            ),
        )
        .unwrap();
    }

    /// Run the whole conversation: `task` opens it, `artifacts` are named to the
    /// judge, and `answers` are the judge side's, in order. Returns every
    /// judge-side call.
    fn converse(&self, seam: Seam, task: &str, artifacts: &[&str], answers: &[&str]) -> Vec<Call> {
        for who in ["worker", "judge"] {
            self.harness_config(who);
            let _ = std::fs::remove_file(self.root.join(format!("{who}.jsonl")));
        }
        let script: String = answers.iter().map(|answer| format!("{answer}\n")).collect();
        std::fs::write(self.root.join("judge.script"), script).unwrap();
        let bin = match seam {
            Seam::Spawned => format!("      bin: {:?}\n", doubles::oneharness_cli()),
            Seam::InProcess => String::new(),
        };
        let config = self.root.join("onejudge.yaml");
        std::fs::write(
            &config,
            format!(
                "provider:\n  kind: split\n  skill:\n    kind: oneharness\n    worker_config: {:?}\n  \
                 judges:\n    - label: reviewer\n      kind: oneharness\n{bin}      judge_config: {:?}\n\
                 task: {task:?}\nsession: judge-images\n\
                 user:\n  persona: A staff engineer reviewing a rollout plan.\n  \
                 done_when: the plan names a rollback step\n  max_turns: 4\n  settle_on_noop: false\n\
                 assessment: What would you improve?\n",
                self.path("worker.toml"),
                self.path("judge.toml"),
            ),
        )
        .unwrap();
        let output = Command::new(doubles::onejudge_cli())
            .arg("run")
            .arg(&config)
            .args(artifacts.iter().flat_map(|path| ["--artifact", path]))
            .args(["--format", "json"])
            .current_dir(&self.worktree)
            .env("XDG_CONFIG_HOME", self.root.join("config-home"))
            .env("APPDATA", self.root.join("config-home"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let left = std::fs::read_to_string(self.root.join("judge.script")).unwrap();
        assert_eq!(left, "", "every scripted answer was asked for");
        self.judge_calls()
    }

    fn judge_calls(&self) -> Vec<Call> {
        std::fs::read_to_string(self.root.join("judge.jsonl"))
            .unwrap()
            .lines()
            .map(|line| {
                let line: serde_json::Value = serde_json::from_str(line).unwrap();
                let prompt = line["handed"].as_str().unwrap().to_string();
                Call {
                    shape: if prompt.contains("completion supervisor") {
                        "supervisor"
                    } else if prompt.contains("Assessment request:") {
                        "assessment"
                    } else {
                        "judgement"
                    },
                    prompt,
                    images: line["images"].as_array().unwrap().clone(),
                }
            })
            .collect()
    }

    /// `prompt` with what differs per run replaced: this journey's root — and the
    /// platform's separator in a path under it — and the history file the producer
    /// named.
    fn normalized(&self, prompt: &str) -> String {
        let root = self.root.display().to_string();
        let history = self.path("history");
        prompt
            .lines()
            .map(|line| match line.strip_prefix("  - ") {
                Some(path) if path.starts_with(&history) => "  - {{HISTORY_FILE}}".to_string(),
                _ if line.contains(&root) => line
                    .replace(&root, "{{ROOT}}")
                    .replace(std::path::MAIN_SEPARATOR, "/"),
                _ => line.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The judge side of a two-turn conversation that takes every road a judge-side
/// call can: a supervisor answer that does not parse (a re-ask), an evidence
/// request from each kind of call (a follow-up), and `message` as the worker's
/// second instruction.
fn every_road(message: &str) -> Vec<String> {
    vec![
        "I think it needs more work.".into(),
        r#"{"tool":"git_status"}"#.into(),
        serde_json::json!({"completion": false, "message": message, "reason": "no rollback"})
            .to_string(),
        r#"{"completion":true,"reason":"the plan names a rollback step"}"#.into(),
        r#"{"tool":"git_status"}"#.into(),
        r#"{"value":true,"reason":"step 2 is the rollback"}"#.into(),
        r#"{"tool":"git_status"}"#.into(),
        "Name an owner for each step.".into(),
    ]
}

/// The shape of each call [`every_road`] answers, in order.
const EVERY_ROAD: [&str; 8] = [
    "supervisor",
    "supervisor",
    "supervisor",
    "supervisor",
    "judgement",
    "judgement",
    "assessment",
    "assessment",
];

fn shapes(calls: &[Call]) -> Vec<&'static str> {
    calls.iter().map(|call| call.shape).collect()
}

fn strs(answers: &[String]) -> Vec<&str> {
    answers.iter().map(String::as_str).collect()
}

/// A conversation with no image to attach prompts its judge exactly as onejudge
/// did before it attached any (`tests/golden/judge-prompts/`): the worker changes
/// a text file, and the artifacts are a text file and a directory whose image is
/// listed and no more.
#[test]
fn a_judge_handed_no_image_is_prompted_as_before_images_existed() {
    for (seam, name) in [
        (Seam::Spawned, "judge-images-none-spawned"),
        (Seam::InProcess, "judge-images-none-linked"),
    ] {
        let journey = Journey::new(name);
        std::fs::write(journey.root.join("next.md"), "1. Deploy.\n2. Roll back.\n").unwrap();
        let task = format!(
            "Write the rollout plan. [[worker-copy:{}|plan.md]]",
            journey.path("next.md")
        );
        let answers = every_road("Name the rollback step.");
        let artifacts =
            ["plan.md", "ignored"].map(|name| journey.worktree.join(name).display().to_string());
        let artifacts = artifacts.each_ref().map(String::as_str);
        let calls = journey.converse(seam, &task, &artifacts, &strs(&answers));
        assert_eq!(shapes(&calls), EVERY_ROAD);
        for call in &calls {
            assert!(call.images.is_empty(), "{:?}", call.images);
        }
        let prompts: Vec<String> = calls
            .iter()
            .map(|call| journey.normalized(&call.prompt))
            .collect();
        let golden =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/judge-prompts/no-images.json");
        if std::env::var_os("ONEJUDGE_CAPTURE_JUDGE_PROMPTS").is_some() {
            std::fs::create_dir_all(golden.parent().unwrap()).unwrap();
            let text = serde_json::to_string_pretty(&prompts).unwrap();
            std::fs::write(&golden, format!("{text}\n")).unwrap();
            continue;
        }
        let expected: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(&golden).unwrap()).unwrap();
        assert_eq!(prompts, expected);
    }
}
