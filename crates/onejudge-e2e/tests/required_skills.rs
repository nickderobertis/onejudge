//! A conversation's required repository skills, over both ways onejudge runs
//! oneharness: the linked engine in process, and the released `oneharness` CLI
//! spawned. All of oneharness is real on each; only the paid harness is doubled,
//! by `onejudge-fake-harness`, which records every request it was started with.
//!
//! The config is a file's worth of YAML resolved into a [`Plan`] and driven by
//! `run_plan`, the entry point `onejudge run` reaches. It names two skills
//! planted in the worktree — one under each directory oneharness looks in — and
//! the journey reads back what the *harness* was handed on every worker turn,
//! what every judge-side prompt said, and what the report recorded.
use std::path::{Path, PathBuf};

use onejudge::cli::{exit_code, run_plan, Config, Format, Plan};
use onejudge::{
    Role, REQUIRED_SKILLS_CRITERION, REQUIRED_SKILLS_INSTRUCTION, REQUIRED_SKILLS_PROMPT_MARKER,
};
use onejudge_test_doubles::{self as doubles, support};

/// The two skills every journey requires: where each lives under the worktree,
/// its body, and the SHA-256 of that body's bytes.
const SKILLS: [(&str, &str, &str, &str); 2] = [
    (
        "alpha-flow",
        ".agents/skills",
        "---\nname: alpha-flow\n---\nAlways write the changelog entry first.\n",
        "b56c3fe342542c24e29a42322ca5b734770742fcd372a20789bfb94fc690e268",
    ),
    (
        "beta-check",
        ".claude/skills",
        "---\nname: beta-check\n---\nRun the smoke suite before reporting.\n",
        "e955784488c5fdb08929a3e21532b27c82c7d61a370488989489a90e220ed7d6",
    ),
];

const DONE_WHEN: &str = "the work is done";

/// One journey's directory: a worktree that is a repository root holding the
/// worker's skill and both required skills, and outside it the oneharness
/// config both sides run under and the records the doubled harness writes.
struct Sandbox {
    root: PathBuf,
    worktree: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        // Neither the host's oneharness overrides nor its user file may decide
        // what the journey asserts; nextest runs each test in its own process.
        for (key, _) in std::env::vars() {
            if key.starts_with("ONEHARNESS_") {
                std::env::remove_var(key);
            }
        }
        let root = support::scratch_path(name);
        let _ = std::fs::remove_dir_all(&root);
        let worktree = root.join("worktree");
        // The repository root the skill search climbs to and stops at.
        std::fs::create_dir_all(worktree.join(".git")).unwrap();
        let config_home = root.join("config-home");
        std::fs::create_dir_all(&config_home).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &config_home);
        std::env::set_var("APPDATA", &config_home);
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        let sandbox = Self { root, worktree };
        // The worker's own skill: its body is the system prompt, and scripts the
        // doubled harness to record every request a worker turn starts it with.
        std::fs::write(
            sandbox.worktree.join("SKILL.md"),
            format!(
                "---\nname: worker\n---\n[[reply:did the work]][[record-harness:{}]]\n",
                sandbox.worker_record().display()
            ),
        )
        .unwrap();
        for (skill, at, body, _) in SKILLS {
            let dir = sandbox.worktree.join(at).join(skill);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), body).unwrap();
        }
        std::fs::write(
            sandbox.harness_config(),
            format!(
                "harnesses = [\"claude-code:pinned\"]\nhistory_dir = {:?}\n\n\
                 [harness.claude-code]\nbin = {:?}\n\
                 [harness.claude-code.variant.pinned.env]\n\
                 ONEJUDGE_FAKE_HARNESS_PROMPT_LOG = {:?}\n",
                sandbox.root.join("history").display().to_string(),
                doubles::fake_harness(),
                sandbox.prompt_log().display().to_string(),
            ),
        )
        .unwrap();
        sandbox
    }

    fn harness_config(&self) -> PathBuf {
        self.root.join("oneharness.toml")
    }

    fn worker_record(&self) -> PathBuf {
        self.root.join("worker-requests.jsonl")
    }

    fn prompt_log(&self) -> PathBuf {
        self.root.join("prompts.jsonl")
    }

    fn skill_md(&self, skill: &str) -> PathBuf {
        let (_, at, _, _) = SKILLS.iter().find(|(name, ..)| *name == skill).unwrap();
        at.split('/')
            .fold(self.worktree.clone(), |path, part| path.join(part))
            .join(skill)
            .join("SKILL.md")
    }

    /// The plan the config states: one `oneharness` provider for both sides —
    /// spawning the released CLI when `spawned`, else the linked engine — a
    /// supervisor that continues once, a completion criterion and an assessment.
    fn plan(&self, spawned: bool, required: &[&str]) -> Plan {
        let bin = if spawned {
            format!("  bin: {:?}\n", doubles::oneharness_cli())
        } else {
            String::new()
        };
        // Debug-quoted whole, so a Windows path's backslashes survive the YAML scalar.
        let task = format!(
            "do the work [[artifact-evaluator:{}]][[artifact-supervisor-turns:2]]",
            self.root.join("evaluated.log").display()
        );
        let yaml = format!(
            "provider:\n  kind: oneharness\n{bin}  worker_config: {config:?}\n  judge_config: {config:?}\n\
             skill: {skill:?}\nrequired_skills: {required:?}\n\
             task: {task:?}\n\
             session: required-skills\n\
             user:\n  persona: a reviewer\n  done_when: {DONE_WHEN:?}\n  max_turns: 3\n  \
             settle_on_noop: false\n\
             assessment: assess the work\n",
            config = self.harness_config().display().to_string(),
            skill = self.worktree.display().to_string(),
        );
        Config::from_yaml(&yaml).unwrap().into_plan().unwrap()
    }

    /// The same worker, judged by a `split` panel that models nothing: a
    /// `command` judge that records every frame it is sent, and an `llmlint`
    /// judge whose every run records its argv.
    fn split_plan(&self, required: &[&str]) -> Plan {
        std::env::set_var("ONEJUDGE_FAKE_LLMLINT_ARGV", self.llmlint_argv());
        // JSON-quoted so a Windows path's backslashes survive the YAML scalar.
        let record =
            serde_json::to_string(&format!("[[record:{}]]", self.frames().display())).unwrap();
        let yaml = format!(
            "provider:\n  kind: split\n  skill:\n    kind: oneharness\n    worker_config: {config:?}\n  \
             judges:\n    - kind: command\n      label: scripted\n      command: [{echo:?}, {record}]\n    \
             - kind: llmlint\n      label: lint\n      bin: {llmlint:?}\n\
             skill: {skill:?}\nrequired_skills: {required:?}\n\
             task: do the work\nsession: required-skills-split\n\
             user:\n  persona: a reviewer\n  done_when: {DONE_WHEN:?}\n  max_turns: 2\n  \
             settle_on_noop: false\n\
             assessment: assess the work\n",
            config = self.harness_config().display().to_string(),
            echo = doubles::echo_provider(),
            llmlint = doubles::fake_llmlint(),
            skill = self.worktree.display().to_string(),
        );
        Config::from_yaml(&yaml).unwrap().into_plan().unwrap()
    }

    fn frames(&self) -> PathBuf {
        self.root.join("command-judge-frames.jsonl")
    }

    fn llmlint_argv(&self) -> PathBuf {
        self.root.join("llmlint-argv.jsonl")
    }

    /// Every frame the `command` judge was sent, in order.
    fn command_judge_frames(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.frames())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Every request a worker turn started the harness with: its argv, and the
    /// system-prompt file oneharness passed when it used one.
    fn worker_requests(&self) -> Vec<String> {
        std::fs::read_to_string(self.worker_record())
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                let mut text = value["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|arg| arg.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join("\n");
                text.push('\n');
                text.push_str(value["system_file"].as_str().unwrap_or_default());
                text.push_str(value["stdin"].as_str().unwrap_or_default());
                text
            })
            .collect()
    }

    /// Every judge-side prompt the harness was handed, with the directory the
    /// harness ran in.
    fn judge_prompts(&self) -> Vec<(String, String)> {
        std::fs::read_to_string(self.prompt_log())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|value| value["side"] == "judge")
            .map(|value| {
                (
                    value["prompt"].as_str().unwrap().to_string(),
                    value["cwd"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }
}

/// Which judge-side call a prompt is.
fn kind_of(prompt: &str) -> &'static str {
    if prompt.contains("completion supervisor") {
        "supervisor"
    } else if prompt.contains("Assessment request:") {
        "assessment"
    } else {
        "completion"
    }
}

fn same_dir(left: &str, right: &Path) -> bool {
    std::fs::canonicalize(left).unwrap() == std::fs::canonicalize(right).unwrap()
}

#[test]
fn both_required_skills_reach_the_harness_every_worker_turn_and_every_judge_prompt_on_both_seams() {
    for spawned in [false, true] {
        let sandbox = Sandbox::new(&format!("required-skills-{spawned}"));
        let summary = run_plan(
            sandbox.plan(spawned, &["alpha-flow", "beta-check"]),
            Format::Json,
            &mut |_| {},
        )
        .unwrap_or_else(|e| panic!("spawned {spawned}: {e}"));
        assert_eq!(exit_code(&summary), 0, "spawned {spawned}");
        let report = &summary.report;
        assert_eq!(report.transcript.assistant_turns(), 2, "spawned {spawned}");

        // The harness itself was started with both skills on each worker turn:
        // oneharness delivered them, in the order the config named them.
        let requests = sandbox.worker_requests();
        assert_eq!(requests.len(), 2, "spawned {spawned}: {requests:?}");
        for request in &requests {
            let mut after = 0;
            for (skill, _, body, _) in SKILLS {
                let opening = format!("<required-skill name=\"{skill}\"");
                let at = request[after..]
                    .find(&opening)
                    .unwrap_or_else(|| panic!("spawned {spawned}: no `{skill}` in {request}"));
                after += at;
                let instruction = body.lines().last().unwrap();
                assert!(
                    request.contains(instruction),
                    "spawned {spawned}: {request}"
                );
            }
        }

        // The report records each skill as located, with one delivery per turn.
        assert_eq!(report.required_skills.len(), 2, "spawned {spawned}");
        for (recorded, (skill, _, _, sha256)) in report.required_skills.iter().zip(SKILLS) {
            assert_eq!(recorded.name, skill);
            let skill_md = sandbox.skill_md(skill);
            assert!(Path::new(&recorded.skill_md).is_absolute());
            assert!(
                same_dir(&recorded.skill_md, &skill_md),
                "{}",
                recorded.skill_md
            );
            assert_eq!(recorded.sha256, sha256, "{skill}");
            assert_eq!(
                recorded
                    .deliveries
                    .iter()
                    .map(|d| (d.turn, d.delivery.as_str()))
                    .collect::<Vec<_>>(),
                // The second turn resumes the first's session, which already holds
                // each skill; the system channel carries its text again all the same.
                [(1, "system"), (2, "session")],
                "spawned {spawned}: {skill}"
            );
        }

        // Every judge-side prompt lists both skills and holds the worker to them:
        // two supervisor decisions, the final completion judgment, the assessment.
        let prompts = sandbox.judge_prompts();
        assert_eq!(
            prompts.iter().map(|(p, _)| kind_of(p)).collect::<Vec<_>>(),
            ["supervisor", "supervisor", "completion", "assessment"],
            "spawned {spawned}"
        );
        for (index, (prompt, cwd)) in prompts.iter().enumerate() {
            let kind = kind_of(prompt);
            assert!(
                prompt.contains(REQUIRED_SKILLS_PROMPT_MARKER),
                "{kind}: {prompt}"
            );
            assert!(
                prompt.contains("Read each `SKILL.md` before ruling"),
                "{kind}: {prompt}"
            );
            // Deliveries recorded so far: one turn at the first decision, both after.
            let delivered = if index == 0 {
                "turn 1 (system)"
            } else {
                "turn 1 (system), turn 2 (session)"
            };
            for (recorded, (skill, ..)) in report.required_skills.iter().zip(SKILLS) {
                let listed = format!(
                    "  - {skill}\n    SKILL.md: {}\n    sha256: {}\n    Delivered to the worker: {delivered}\n",
                    recorded.skill_md, recorded.sha256
                );
                assert!(prompt.contains(&listed), "{kind}: {prompt}");
            }
            // The clause rides the criterion — a completion judgment and a
            // supervisor decision carry one; an assessment has no criterion.
            assert_eq!(
                prompt.contains(&format!("{DONE_WHEN}\n\n{REQUIRED_SKILLS_CRITERION}")),
                kind != "assessment",
                "{kind}: {prompt}"
            );
            // The judge runs in the worktree, where the paths it was named are.
            assert!(same_dir(cwd, &sandbox.worktree), "{kind}: ran in {cwd}");
        }
        // And the verdict that decides the run was scored against that criterion.
        assert_eq!(
            report.verdicts[0].criterion,
            format!("{DONE_WHEN}\n\n{REQUIRED_SKILLS_CRITERION}")
        );
    }
}

#[test]
fn a_conversation_requiring_no_skills_sends_none_and_records_none_on_both_seams() {
    for spawned in [false, true] {
        let sandbox = Sandbox::new(&format!("required-skills-none-{spawned}"));
        let summary = run_plan(sandbox.plan(spawned, &[]), Format::Json, &mut |_| {}).unwrap();
        assert_eq!(exit_code(&summary), 0, "spawned {spawned}");
        assert!(summary.report.required_skills.is_empty());
        let requests = sandbox.worker_requests();
        assert_eq!(requests.len(), 2, "spawned {spawned}");
        assert!(
            requests.iter().all(|r| !r.contains("<required-skill")),
            "spawned {spawned}: {requests:?}"
        );
        let prompts = sandbox.judge_prompts();
        assert_eq!(prompts.len(), 4, "spawned {spawned}");
        for (prompt, _) in &prompts {
            assert!(!prompt.contains(REQUIRED_SKILLS_PROMPT_MARKER), "{prompt}");
            assert!(!prompt.contains(REQUIRED_SKILLS_CRITERION), "{prompt}");
        }
        assert_eq!(summary.report.verdicts[0].criterion, DONE_WHEN);
    }
}

/// The `required_skills` member of a command judge's frame: at the top of a
/// `supervisor` or `assess` request, inside a `judge` request's `evidence`.
fn frame_skills(frame: &serde_json::Value) -> &serde_json::Value {
    if frame["op"] == "judge" {
        &frame["evidence"]["required_skills"]
    } else {
        &frame["required_skills"]
    }
}

#[test]
fn a_split_panels_command_judge_is_sent_the_required_skills_in_every_frame_and_its_llmlint_judge_still_runs(
) {
    let sandbox = Sandbox::new("required-skills-split");
    let summary = run_plan(
        sandbox.split_plan(&["alpha-flow", "beta-check"]),
        Format::Json,
        &mut |_| {},
    )
    .unwrap();
    let report = &summary.report;
    assert_eq!(report.transcript.assistant_turns(), 2);
    assert_eq!(sandbox.worker_requests().len(), 2);

    // The command judge reads frames, not a prompt: each one it was sent — every
    // supervisor decision, the completion judgment, the assessment — carries the
    // instruction and both skills as the report records them, with the
    // deliveries of exactly the worker turns that frame's transcript holds.
    let frames = sandbox.command_judge_frames();
    let ops: Vec<&str> = frames.iter().map(|f| f["op"].as_str().unwrap()).collect();
    assert_eq!(
        ops.iter().filter(|op| **op == "judge").count(),
        1,
        "{ops:?}"
    );
    assert_eq!(
        ops.iter().filter(|op| **op == "assess").count(),
        1,
        "{ops:?}"
    );
    assert!(ops.contains(&"supervisor"), "{ops:?}");
    for frame in &frames {
        let op = frame["op"].as_str().unwrap();
        let skills = frame_skills(frame);
        assert_eq!(skills["instruction"], REQUIRED_SKILLS_INSTRUCTION, "{op}");
        let turns = frame["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == serde_json::json!(Role::Assistant))
            .count();
        assert!(turns >= 1, "{op}: {frame}");
        let delivered: Vec<_> = [(1, "system"), (2, "session")][..turns]
            .iter()
            .map(|(turn, delivery)| serde_json::json!({"turn": turn, "delivery": delivery}))
            .collect();
        let listed = skills["skills"].as_array().unwrap();
        assert_eq!(listed.len(), 2, "{op}: {skills}");
        for (sent, (recorded, (skill, _, _, sha256))) in
            listed.iter().zip(report.required_skills.iter().zip(SKILLS))
        {
            assert_eq!(sent["name"], skill, "{op}");
            let skill_md = sent["skill_md"].as_str().unwrap();
            assert!(Path::new(skill_md).is_absolute(), "{op}: {skill_md}");
            assert_eq!(skill_md, recorded.skill_md, "{op}");
            assert!(same_dir(skill_md, &sandbox.skill_md(skill)), "{op}");
            assert_eq!(sent["sha256"], sha256, "{op}");
            assert_eq!(sent["deliveries"], serde_json::json!(delivered), "{op}");
        }
        // The clause rides the criterion the frame already carries.
        let composed = format!("{DONE_WHEN}\n\n{REQUIRED_SKILLS_CRITERION}");
        match op {
            "supervisor" => assert_eq!(frame["done_when"], composed),
            "judge" => assert_eq!(frame["criterion"], composed),
            _ => {}
        }
    }
    // The turn cap ends the run after the second worker turn, so the supervisor
    // decided once; the completion judgment is sent both turns' deliveries.
    let judgment = frames.iter().find(|f| f["op"] == "judge").unwrap();
    assert_eq!(
        frame_skills(judgment)["skills"][0]["deliveries"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{judgment}"
    );

    // The llmlint judge has no prompt and no criterion to carry them: a run
    // naming required skills still lints, with the argv it always had.
    let lints = std::fs::read_to_string(sandbox.llmlint_argv()).unwrap();
    assert!(
        lints.lines().any(|line| line.contains("\"lint\"")),
        "{lints}"
    );
    for (skill, ..) in SKILLS {
        assert!(!lints.contains(skill), "{lints}");
    }
}

#[test]
fn a_split_panels_command_judge_is_sent_no_required_skills_member_when_none_are_named() {
    let sandbox = Sandbox::new("required-skills-split-none");
    let summary = run_plan(sandbox.split_plan(&[]), Format::Json, &mut |_| {}).unwrap();
    assert!(summary.report.required_skills.is_empty());
    let frames = sandbox.command_judge_frames();
    assert!(frames.iter().any(|f| f["op"] == "supervisor"));
    assert!(frames.iter().any(|f| f["op"] == "judge"));
    assert!(frames.iter().any(|f| f["op"] == "assess"));
    for frame in &frames {
        assert!(!frame.to_string().contains("required_skills"), "{frame}");
        if frame["op"] == "supervisor" {
            assert_eq!(frame["done_when"], DONE_WHEN);
        }
    }
}
