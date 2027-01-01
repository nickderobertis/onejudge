//! Sealed conversations, end to end: a conversation whose sides run inside one
//! oneharness confidentiality domain (`docs/sealed.md`).
//!
//! Every journey drives the real `onejudge` binary, or the public library seam
//! an embedder drives (`cli::run_plan_observing_reporting_failure`), with
//! oneharness running for real in process and only the paid harness doubled:
//! `onejudge-fake-harness`, pinned as a cleared `claude-code` variant through
//! ordinary oneharness config, answering the billing handshake a sealed turn
//! opens with. A command judge is `onejudge-scripted-command` speaking
//! `docs/protocol.md`, a program on every platform, where a shell script is not.
//!
//! **Canaries.** Every string a journey plants where sealed content lives — a
//! prompt, a reply, a tool's argument and output, a child's stdout and stderr,
//! a judge's reason — carries [`CANARY`], and so does the name of each domain's
//! root, so one search finds any of them, and any path under a domain root, in
//! a place it must never reach. Nothing here is real data: every value is
//! synthetic and says so.
//!
//! **Platforms.** Every journey runs on Linux, macOS and Windows but the ones
//! that redirect a live turn — an interrupt, or a note delivered into one — which
//! need oneharness's control socket, a unix socket on every run, sealed or not.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use oneharness_core::io::confidentiality::{Domain, LiveArea};
use onejudge::cli::{CliError, Config, Plan, RunFailure, RunSummary};
use onejudge::{Observation, SealedRef};
use onejudge_test_doubles::{self as doubles, support};

/// What every planted string and every domain root's name carries.
const CANARY: &str = "qzcanary";
/// The domain most journeys seal in, and a second one a side can disagree in.
const DOMAIN: &str = "acme-sealed";
const OTHER: &str = "other-sealed";

/// `what`, as a planted string: `qzcanary-<what>`.
fn canary(what: &str) -> String {
    format!("{CANARY}-{what}")
}

/// One journey's directory: a worktree, the domains' roots and keys, the shared
/// oneharness history every unsealed reader sees, onejudge's watch store, and
/// the logs the doubles write.
struct Sandbox {
    root: PathBuf,
    /// The opener's live area this journey's worktree is placed in, handed to
    /// every onejudge it runs: a sealed turn runs only inside its live area.
    inside: std::cell::RefCell<Option<LiveArea>>,
}

impl Drop for Sandbox {
    /// Remove the domains' roots, which live outside the journey's directory.
    fn drop(&mut self) {
        for domain in [DOMAIN, OTHER] {
            let _ = std::fs::remove_dir_all(self.domain_root(domain));
        }
    }
}

impl Sandbox {
    fn new(name: &str) -> Self {
        // Neither the host's oneharness overrides nor its user file may reach a
        // journey, in this process (the library seam) or in a child. The one
        // name kept is where the gate built the doubles: under coverage they
        // are not beside this test binary, so scrubbing it loses them.
        for (key, _) in std::env::vars() {
            if key == doubles::DOUBLES_DIR_ENV {
                continue;
            }
            if key.starts_with("ONEHARNESS_") || key.starts_with("ONEJUDGE_") {
                std::env::remove_var(key);
            }
        }
        let root = support::scratch_path(name);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("worktree")).unwrap();
        let sandbox = Self {
            root,
            inside: std::cell::RefCell::default(),
        };
        for (key, value) in sandbox.env() {
            std::env::set_var(key, value);
        }
        sandbox
    }

    /// The environment every process of a journey runs in.
    ///
    /// Windows resolves oneharness's session store (and onejudge's judge
    /// defaults) under `%LOCALAPPDATA%` and user config under `%APPDATA%`, not
    /// the XDG names; left at the runner's, every journey and every other suite
    /// share one store, and a session another suite bound to its own harness
    /// refuses this journey's turn.
    fn env(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            ("HOME", self.root.join("home")),
            ("XDG_CONFIG_HOME", self.root.join("home/.config")),
            ("XDG_STATE_HOME", self.root.join("home/.state")),
            ("APPDATA", self.root.join("home/.config")),
            ("LOCALAPPDATA", self.root.join("home/.state")),
            ("ONEJUDGE_WATCH_DIR", self.watch()),
        ]
    }

    /// Where the conversation runs: inside the opener's area once the journey
    /// has one, the way an engine places a sealed node's worktree under the
    /// area's `work_dir`; beside the domains' roots before that.
    fn worktree(&self) -> PathBuf {
        match &*self.inside.borrow() {
            Some(live) => live.work_dir().join("worktree"),
            None => self.root.join("worktree"),
        }
    }

    /// Open an area of `domain` as its opener would, place the worktree inside
    /// it, and hand it down — to every onejudge this journey runs, and to this
    /// process for the library seam. The area is the opener's: closed by
    /// [`leave`](Self::leave), never by onejudge.
    fn opener(&self, domain: &Domain) -> LiveArea {
        self.inherit(domain.open_live("opener").expect("the opener's area"))
    }

    /// Place the worktree inside `live` and hand `live` down, as [`opener`](Self::opener).
    fn inherit(&self, live: LiveArea) -> LiveArea {
        assert!(
            self.inside.borrow().is_none(),
            "one opener's area at a time"
        );
        *self.inside.borrow_mut() = Some(live.clone());
        std::fs::create_dir_all(self.worktree()).unwrap();
        for (key, value) in live.child_env() {
            std::env::set_var(key, value);
        }
        live
    }

    /// Stop handing the opener's area down and close it, as an opener does
    /// once the conversation it ran is over.
    fn leave(&self) {
        let live = self.inside.borrow_mut().take().expect("an opener's area");
        for (key, _) in live.child_env() {
            std::env::remove_var(key);
        }
        live.close().unwrap();
    }

    /// The environment an opener hands its child: its area's, when it has one.
    fn handed(&self) -> Vec<(String, String)> {
        self.inside
            .borrow()
            .as_ref()
            .map(LiveArea::child_env)
            .unwrap_or_default()
    }

    fn watch(&self) -> PathBuf {
        self.root.join("watch")
    }

    fn shared_history(&self) -> PathBuf {
        self.root.join("shared-history")
    }

    /// Every prompt a harness of this journey was handed, by either party.
    fn prompt_log(&self) -> PathBuf {
        self.root.join("prompts.jsonl")
    }

    /// `domain`'s root: short, under `/tmp` on unix, because a sealed Claude
    /// Code turn binds its sandbox's sockets under the live area, and
    /// oneharness refuses a root that would put one past the platform's
    /// unix-socket limit (47 bytes on Linux). Windows binds none, so there it is
    /// under the temporary directory. Named for this journey, so no two journeys
    /// share one.
    fn domain_root(&self, domain: &str) -> PathBuf {
        use std::hash::{Hash, Hasher};
        let mut journey = std::collections::hash_map::DefaultHasher::new();
        self.root.hash(&mut journey);
        let base = if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        base.join(format!("{CANARY}-{:08x}-{domain}", journey.finish() as u32))
    }

    /// One oneharness config file running the fake harness as a cleared variant.
    ///
    /// `sealed` names the domain the file seals in; `declared` are the domains it
    /// declares (so a file can declare one it does not name, for a conversation
    /// sealed through `ONEHARNESS_DOMAIN`); `env` lands in the variant's
    /// environment, which is how each side's double is scripted.
    fn harness_config(
        &self,
        file: &str,
        sealed: Option<&str>,
        declared: &[&str],
        env: &[(&str, String)],
    ) -> PathBuf {
        self.chain_config(file, sealed, declared, &[("cleared", env)])
    }

    /// [`harness_config`](Self::harness_config) with a fallback chain of
    /// `variants`, each with its own environment.
    fn chain_config(
        &self,
        file: &str,
        sealed: Option<&str>,
        declared: &[&str],
        variants: &[(&str, &[(&str, String)])],
    ) -> PathBuf {
        let mut text = String::new();
        if let Some(domain) = sealed {
            text.push_str(&format!("domain = {domain:?}\n"));
        }
        let chain: Vec<String> = variants
            .iter()
            .map(|(variant, _)| format!("\"claude-code:{variant}\""))
            .collect();
        text.push_str(&format!(
            "harnesses = [{}]\nrun_mode = \"fallback\"\nhistory_dir = {:?}\n",
            chain.join(", "),
            self.shared_history().display().to_string()
        ));
        for domain in declared {
            text.push_str(&format!(
                "[domains.{domain}]\nroot = {:?}\nkey = {{ file = {:?} }}\nbilling = \"api-key\"\n",
                self.domain_root(domain).display().to_string(),
                self.root
                    .join(format!("{domain}.key"))
                    .display()
                    .to_string(),
            ));
        }
        text.push_str(&format!(
            "[harness.claude-code]\nbin = {:?}\n",
            doubles::fake_harness()
        ));
        let cleared: Vec<String> = declared.iter().map(|d| format!("{d:?}")).collect();
        for (variant, env) in variants {
            text.push_str(&format!(
                "[harness.claude-code.variant.{variant}]\nbilling = \"api-key\"\n\
                 cleared_domains = [{}]\n[harness.claude-code.variant.{variant}.env]\n\
                 ANTHROPIC_API_KEY = \"synthetic-key-not-a-credential\"\n\
                 ONEJUDGE_FAKE_HARNESS_PROMPT_LOG = {:?}\n",
                cleared.join(", "),
                self.prompt_log().display().to_string(),
            ));
            for (name, value) in *env {
                text.push_str(&format!("{name} = {value:?}\n"));
            }
        }
        let path = self.root.join(file);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// Create `domain`'s root and key, as `oneharness domain init` does, from a
    /// config that declares it.
    fn init_domain(&self, domain: &str) -> Domain {
        let config = self.harness_config("init.toml", Some(domain), &[domain], &[]);
        let loaded = oneharness_core::io::config::load(&[config], false, &self.worktree())
            .expect("the journey's config loads");
        let domain = Domain::from_config(&loaded.config)
            .expect("the domain is declared")
            .expect("the config names it");
        domain.init().expect("a fresh root and key");
        domain
    }

    /// A command judge speaking `docs/protocol.md` (`onejudge-scripted-command
    /// judge`): it records the environment it was started with and the request
    /// it was handed under `<name>.*`, says something on stderr, and answers by
    /// `mode` — `continue-once`, `complete`, `continue`, `no-instruction`,
    /// `exit` or `malformed`, as that double documents — every word it says
    /// carrying `qzcanary-<name>`.
    fn command_judge(&self, name: &str, mode: &str) -> Vec<String> {
        vec![
            doubles::scripted_command().to_string(),
            "judge".to_string(),
            self.root.join(name).display().to_string(),
            canary(name),
            mode.to_string(),
        ]
    }

    /// Run the `onejudge` binary in the worktree, with `extra` in its
    /// environment.
    fn onejudge(&self, args: &[&str], extra: &[(String, String)]) -> Output {
        self.command(args, extra)
            .output()
            .expect("the onejudge binary runs")
    }

    /// The `onejudge` binary, ready to run in the worktree with `extra` in its
    /// environment and its streams captured.
    fn command(&self, args: &[&str], extra: &[(String, String)]) -> Command {
        let mut command = Command::new(doubles::onejudge_cli());
        command.args(args).current_dir(self.worktree());
        for (key, _) in std::env::vars() {
            if key.starts_with("ONEHARNESS_") || key.starts_with("ONEJUDGE_") {
                command.env_remove(key);
            }
        }
        command.envs(self.env());
        command.envs(self.handed());
        command.envs(extra.iter().map(|(name, value)| (name, value)));
        command
    }

    /// Write `yaml` as the journey's config and hand back its path.
    fn config(&self, yaml: &str) -> String {
        let path = self.root.join("onejudge.yaml");
        std::fs::write(&path, yaml).unwrap();
        path.display().to_string()
    }

    /// The plan `yaml` resolves to, run from the journey's worktree — the way an
    /// embedder moves a plan onto its own tree after building it.
    fn plan(&self, yaml: &str) -> Result<Plan, CliError> {
        let mut plan = Config::from_yaml(yaml)?.into_plan()?;
        plan.conversation.skill.dir = self.worktree().display().to_string();
        Ok(plan)
    }

    /// Every prompt a harness was handed, as `(side, prompt, env)`.
    fn prompts(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.prompt_log())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("one JSON line"))
            .collect()
    }

    /// The text of everything under `dir`, file by file.
    fn read_tree(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return found;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(Self::read_tree(&path));
            } else {
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                found.push((path, text));
            }
        }
        found
    }

    /// Hold every place outside the domain that a journey writes — the shared
    /// oneharness history and onejudge's watch store — to carrying no canary,
    /// and so no sealed content and no path under a domain root.
    fn assert_shared_places_are_clean(&self) {
        for dir in [self.shared_history(), self.watch()] {
            for (path, text) in Self::read_tree(&dir) {
                assert_clean(&path.display().to_string(), &text);
                assert!(
                    !path.display().to_string().contains(CANARY),
                    "a shared file is named for sealed content: {}",
                    path.display()
                );
            }
        }
    }

    /// What `onejudge watch <session>` prints for a finished run, in both
    /// formats.
    fn watched(&self, session: &str) -> String {
        let text = self.onejudge(&["watch", session], &[]);
        let json = self.onejudge(&["watch", session, "--format", "json"], &[]);
        format!("{}{}", streams(&text), streams(&json))
    }
}

/// Both of a process's streams, as one string.
fn streams(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `text`, from `surface`, carries no planted string and no domain-root path.
#[track_caller]
fn assert_clean(surface: &str, text: &str) {
    if let Some(at) = text.find(CANARY) {
        let from = text[..at]
            .char_indices()
            .rev()
            .nth(80)
            .map_or(0, |(i, _)| i);
        let to = (at + 120).min(text.len());
        let to = (to..=text.len())
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(text.len());
        panic!("{surface} carries sealed content: …{}…", &text[from..to]);
    }
}

/// The full report a sealed run stored, read back from the domain store.
fn unseal(domain: &Domain, reference: &SealedRef) -> String {
    let bytes = domain
        .store()
        .expect("the journey holds the domain's key")
        .get(reference, "onejudge-e2e")
        .expect("the reference names a stored report");
    String::from_utf8(bytes).expect("a JSON document")
}

/// The `sealed_report` reference a JSON document (a report, a failure report)
/// names.
fn reference_of(document: &serde_json::Value) -> SealedRef {
    document["sealed_report"]
        .as_str()
        .unwrap_or_else(|| panic!("the document names no sealed report: {document}"))
        .parse()
        .expect("a sealed reference")
}

/// Every string in `full` is present: the planted content stayed readable in
/// the domain.
#[track_caller]
fn assert_kept(full: &str, planted: &[String]) {
    for needle in planted {
        assert!(
            full.contains(needle.as_str()),
            "the sealed report does not hold `{needle}`"
        );
    }
}

/// The live areas left under `domain`'s root, besides the opener's own.
fn live_areas(sandbox: &Sandbox, domain: &str) -> Vec<PathBuf> {
    // oneharness resolves a domain's root before opening an area in it, so the
    // opener's area is spelled as the filesystem resolves it (`/private/tmp` on
    // macOS) while `domain_root` is spelled `/tmp`: compare both resolved.
    let opener = sandbox
        .inside
        .borrow()
        .as_ref()
        .map(|live| std::fs::canonicalize(live.path()).expect("the opener's area exists"));
    let Ok(live) = std::fs::canonicalize(sandbox.domain_root(domain).join("live")) else {
        return Vec::new();
    };
    std::fs::read_dir(live)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| Some(path) != opener.as_ref())
                .collect()
        })
        .unwrap_or_default()
}

/// A plan of one harness worker and one harness judge, each under the config
/// file given, with `body` appended.
fn split_yaml(task: &str, worker: &Path, judge: &Path, body: &str) -> String {
    format!(
        "task: {task:?}\nsession: sealed-journey\nprovider:\n  kind: split\n  skill:\n    \
         kind: oneharness\n    worker_config: {:?}\n  judge:\n    kind: oneharness\n    \
         judge_config: {:?}\n{body}",
        worker.display().to_string(),
        judge.display().to_string(),
    )
}

/// The tail every multi-turn journey shares.
const USER: &str = "user:\n  persona: \"A reviewer.\"\n  max_turns: 3\n";

/// What scripts a harness judge to pass in words of its own.
fn passing(words: &str) -> Vec<(&'static str, String)> {
    vec![(
        "ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER",
        format!("pass:{}", canary(words)),
    )]
}

#[test]
fn sides_resolving_to_different_domains_are_refused_before_any_turn() {
    let sandbox = Sandbox::new("sealed-mixed");
    sandbox.init_domain(DOMAIN);
    sandbox.init_domain(OTHER);
    let both = [DOMAIN, OTHER];
    let acme = sandbox.harness_config("acme.toml", Some(DOMAIN), &both, &[]);
    let other = sandbox.harness_config("other.toml", Some(OTHER), &both, &[]);
    let open = sandbox.harness_config("open.toml", None, &[], &[]);
    let panel = |worker: &Path, judges: &[(&str, &Path)]| {
        let mut yaml = format!(
            "task: \"work\"\nprovider:\n  kind: split\n  skill:\n    kind: oneharness\n    \
             worker_config: {:?}\n  judges:\n",
            worker.display().to_string()
        );
        for (label, config) in judges {
            yaml.push_str(&format!(
                "    - kind: oneharness\n      label: {label}\n      judge_config: {:?}\n",
                config.display().to_string()
            ));
        }
        yaml + USER
    };
    let cases = [
        (
            "a sealed worker beside an unsealed judge",
            panel(&acme, &[("review", &open)]),
            format!("sealed sides differ: worker={DOMAIN} judge[review]=none"),
        ),
        (
            "an unsealed worker beside a sealed judge",
            panel(&open, &[("review", &acme)]),
            format!("sealed sides differ: worker=none judge[review]={DOMAIN}"),
        ),
        (
            "a judge sealed in another domain",
            panel(&acme, &[("review", &other)]),
            format!("sealed sides differ: worker={DOMAIN} judge[review]={OTHER}"),
        ),
        (
            "two judges of a panel that disagree",
            panel(&acme, &[("first", &acme), ("second", &other)]),
            format!(
                "sealed sides differ: worker={DOMAIN} judge[first]={DOMAIN} judge[second]={OTHER}"
            ),
        ),
    ];
    for (case, yaml, refusal) in cases {
        // The binary: exit 2, the refusal naming each side's domain.
        let output = sandbox.onejudge(&["run", &sandbox.config(&yaml)], &[]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{case}: {}",
            streams(&output)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            format!("onejudge: {refusal}"),
            "{case}"
        );
        assert!(output.stdout.is_empty(), "{case}: {}", streams(&output));

        // The library: resolution returns the typed error, each side named.
        match sandbox.plan(&yaml) {
            Err(CliError::SealedSidesDiffer(sides)) => {
                assert_eq!(format!("sealed sides differ: {sides}"), refusal, "{case}");
                assert_eq!(sides.0[0].side, "worker", "{case}");
            }
            other => panic!("{case}: resolved to {other:?}"),
        }

        // No turn ran and no harness was started: nothing was ever handed a
        // prompt, no live area was opened, and no history was written.
        assert!(
            sandbox.prompts().is_empty(),
            "{case}: a harness was started"
        );
        for domain in [DOMAIN, OTHER] {
            assert!(live_areas(&sandbox, domain).is_empty(), "{case}");
        }
        assert!(
            Sandbox::read_tree(&sandbox.shared_history()).is_empty(),
            "{case}: a turn was recorded"
        );
    }
}

/// A stand-in command that leaves a marker the moment it is started, then runs
/// `program`: its argv, and the marker.
fn marking(sandbox: &Sandbox, name: &str, program: &str) -> (Vec<String>, PathBuf) {
    let marker = sandbox.root.join(format!("{name}.started"));
    let command = vec![
        doubles::scripted_command().to_string(),
        "mark".to_string(),
        marker.display().to_string(),
        program.to_string(),
    ];
    (command, marker)
}

#[test]
fn a_sealed_plan_refuses_a_command_worker_and_an_llmlint_judge_before_anything_starts() {
    let sandbox = Sandbox::new("sealed-refuses");
    let domain = sandbox.init_domain(DOMAIN);
    // Sealed by naming the domain, and declared without naming it — the plan a
    // conversation sealed through `ONEHARNESS_DOMAIN` runs under.
    let named = sandbox.harness_config("named.toml", Some(DOMAIN), &[DOMAIN], &passing("llm"));
    let declared = sandbox.harness_config("declared.toml", None, &[DOMAIN], &passing("llm"));
    let (worker, worker_started) = marking(&sandbox, "command-worker", doubles::echo_provider());
    // llmlint's `bin` is one executable, so the double itself leaves the trace:
    // every invocation, the probe included, appends its argv here.
    let lint = doubles::fake_llmlint();
    let lint_started = sandbox.root.join("llmlint.argv");
    let traced = (
        "ONEJUDGE_FAKE_LLMLINT_ARGV".to_string(),
        lint_started.display().to_string(),
    );
    std::env::set_var(&traced.0, &traced.1);
    let judge_started = sandbox.root.join("scan.started");

    let command_worker = |config: &Path| {
        format!(
            "task: \"work\"\nprovider:\n  kind: split\n  skill:\n    kind: command\n    \
             command: {worker:?}\n  judge:\n    kind: oneharness\n    judge_config: {:?}\n{USER}",
            config.display().to_string()
        )
    };
    let llmlint_judge = |config: &Path| {
        format!(
            "task: \"work\"\nprovider:\n  kind: split\n  skill:\n    kind: oneharness\n    \
             worker_config: {config:?}\n  judges:\n    - kind: oneharness\n      label: review\n      \
             judge_config: {config:?}\n    - kind: llmlint\n      label: lint\n      bin: {lint:?}\n{USER}",
            config = config.display().to_string()
        )
    };
    let through_environment = vec![
        ("ONEHARNESS_DOMAIN".to_string(), DOMAIN.to_string()),
        traced.clone(),
    ];

    let refused = [
        (
            "a command worker under a judge whose config names the domain",
            command_worker(&named),
            vec![traced.clone()],
            "sealed conversation refuses command side worker: it cannot be sealed",
        ),
        (
            "a command worker under ONEHARNESS_DOMAIN",
            command_worker(&declared),
            through_environment.clone(),
            "sealed conversation refuses command side worker: it cannot be sealed",
        ),
        (
            "an llmlint judge beside a judge whose config names the domain",
            llmlint_judge(&named),
            vec![traced.clone()],
            "sealed conversation refuses llmlint side lint: it cannot be sealed",
        ),
        (
            "an llmlint judge under ONEHARNESS_DOMAIN",
            llmlint_judge(&declared),
            through_environment.clone(),
            "sealed conversation refuses llmlint side lint: it cannot be sealed",
        ),
    ];
    for (case, yaml, environment, refusal) in &refused {
        let output = sandbox.onejudge(&["run", &sandbox.config(yaml)], environment);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{case}: {}",
            streams(&output)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            format!("onejudge: {refusal}"),
            "{case}"
        );

        // The public library resolution, in the environment the binary ran in.
        for (name, value) in environment {
            std::env::set_var(name, value);
        }
        let resolved = sandbox.plan(yaml);
        for (name, _) in environment.iter().filter(|(name, _)| *name != traced.0) {
            std::env::remove_var(name);
        }
        match resolved {
            Err(error @ CliError::SealedSideRefused { .. }) => {
                assert_eq!(&error.to_string(), refusal, "{case}");
            }
            other => panic!("{case}: resolved to {other:?}"),
        }

        // Nothing started: not the command, not llmlint (whose provider probes
        // its executable the moment it is built), not a harness; and no turn ran.
        for started in [&worker_started, &lint_started, &judge_started] {
            assert!(!started.exists(), "{case}: {} started", started.display());
        }
        assert!(
            sandbox.prompts().is_empty(),
            "{case}: a harness was started"
        );
        assert!(live_areas(&sandbox, DOMAIN).is_empty(), "{case}");
        assert!(
            Sandbox::read_tree(&sandbox.shared_history()).is_empty(),
            "{case}"
        );
    }

    // The same sealed plan with a command judge in the refused side's place runs,
    // inside the area its opener placed the worktree in.
    sandbox.opener(&domain);
    let scan = sandbox.command_judge("scan", "complete");
    let allowed = format!(
        "task: \"work [[reply:done]]\"\nprovider:\n  kind: split\n  skill:\n    kind: oneharness\n    \
         worker_config: {config:?}\n  judges:\n    - kind: oneharness\n      label: review\n      \
         judge_config: {config:?}\n    - kind: command\n      label: scan\n      command: {scan:?}\n{USER}",
        config = named.display().to_string()
    );
    let output = sandbox.onejudge(
        &["run", &sandbox.config(&allowed), "--format", "json"],
        std::slice::from_ref(&traced),
    );
    assert_eq!(output.status.code(), Some(0), "{}", streams(&output));
    assert!(judge_started.exists(), "the command judge never ran");
    sandbox.leave();

    // And an unsealed plan runs each refused kind as it always did.
    let open = sandbox.harness_config("open.toml", None, &[], &passing("llm"));
    std::fs::remove_file(sandbox.prompt_log()).ok();
    for (case, yaml, started) in [
        ("a command worker", command_worker(&open), &worker_started),
        ("an llmlint judge", llmlint_judge(&open), &lint_started),
    ] {
        let output = sandbox.onejudge(
            &["run", &sandbox.config(&yaml), "--format", "json"],
            std::slice::from_ref(&traced),
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "unsealed, {case}: {}",
            streams(&output)
        );
        assert!(started.exists(), "unsealed, {case}: it never started");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(report.get("domain").is_none(), "unsealed, {case}");
        assert!(
            !report["transcript"]["messages"]
                .as_array()
                .unwrap()
                .is_empty(),
            "unsealed, {case}: the report keeps its transcript"
        );
    }
}

/// What a library caller saw of one run: every observation, as the JSON it
/// serializes to, and how the run ended.
struct Embedded {
    observations: Vec<String>,
    result: Result<RunSummary, RunFailure>,
}

/// Drive `plan` through the seam an embedder drives.
fn embed(plan: Plan) -> Embedded {
    embed_watched(plan, |_| {})
}

/// [`embed`], with `watch` handed each observation as it arrives.
fn embed_watched(plan: Plan, mut watch: impl FnMut(&Observation<'_>)) -> Embedded {
    let mut observations = Vec::new();
    let result =
        onejudge::cli::run_plan_observing_reporting_failure(plan, &mut |seen: &Observation<'_>| {
            observations.push(serde_json::to_string(seen).unwrap());
            watch(seen);
            ControlFlow::Continue(())
        });
    Embedded {
        observations,
        result,
    }
}

impl Embedded {
    /// Everything this caller holds, as one string to search.
    fn everything(&self) -> String {
        let mut all = self.observations.join("\n");
        match &self.result {
            Ok(summary) => {
                all.push_str(&serde_json::to_string(&summary.report).unwrap());
                if let Some(done) = &summary.done_when {
                    all.push_str(&done.criterion);
                }
                for eval in &summary.eval_results {
                    all.push_str(&eval.criterion);
                    all.push_str(&eval.reason);
                }
            }
            Err(failure) => {
                all.push_str(&format!("{} {:?}", failure.error, failure.error));
                all.push_str(&serde_json::to_string(&failure.telemetry).unwrap());
                all.push_str(&serde_json::to_string(&failure.processes).unwrap());
                all.push_str(&serde_json::to_string(&failure.judge_decisions).unwrap());
            }
        }
        all
    }
}

/// The worker's task for a sweep: a prompt, a reply, something said, a tool
/// call with its argument and output, and a line on each of its harness
/// child's raw streams — each a planted string, listed beside it.
fn worker_task(extra: &str) -> (String, Vec<String>) {
    let planted: Vec<String> = [
        "worker-prompt",
        "worker-reply",
        "worker-said",
        "tool-argument",
        "tool-output",
        "harness-stdout",
        "harness-stderr",
    ]
    .iter()
    .map(|what| canary(what))
    .collect();
    let task = format!(
        "{} [[reply:{}]] [[say:{}]] [[event:{}]] [[tool-output:{}]] [[raw-stdout:{}]] \
         [[raw-stderr:{}]]{extra}",
        planted[0], planted[1], planted[2], planted[3], planted[4], planted[5], planted[6],
    );
    (task, planted)
}

/// A sealed report's shape, whichever surface printed it: its domain, an empty
/// transcript, the fixed classifications, empty reasons, and no path.
#[track_caller]
fn assert_sealed_shape(report: &serde_json::Value, completion: &str, settled: Option<&str>) {
    assert_eq!(report["domain"], DOMAIN, "{report}");
    assert_eq!(
        report["transcript"]["messages"],
        serde_json::json!([]),
        "{report}"
    );
    assert_eq!(report["completion_reason"], completion, "{report}");
    assert_eq!(
        report
            .get("settled_reason")
            .and_then(|reason| reason.as_str()),
        settled,
        "{report}"
    );
    assert!(report.get("assessment").is_none(), "{report}");
    for verdict in report["verdicts"].as_array().into_iter().flatten() {
        assert_eq!(verdict["criterion"], "", "{report}");
        assert_eq!(verdict["verdict"]["reason"], "", "{report}");
    }
    for turn in report["judge_decisions"].as_array().into_iter().flatten() {
        for decision in turn["decisions"].as_array().unwrap() {
            assert_eq!(decision["reason"], "", "{report}");
        }
    }
    assert_eq!(report["control"], serde_json::Value::Null, "{report}");
    assert_eq!(
        report["supervisor_control"],
        serde_json::Value::Null,
        "{report}"
    );
    assert_no_path(report, report);
}

/// No string anywhere in `value` is a path, and no history file is named.
#[track_caller]
fn assert_no_path(value: &serde_json::Value, whole: &serde_json::Value) {
    match value {
        serde_json::Value::String(text) => assert!(
            !text.starts_with('/') && !text.contains("/live/"),
            "the report names a path `{text}`: {whole}"
        ),
        serde_json::Value::Array(items) => {
            for item in items {
                assert_no_path(item, whole);
            }
        }
        serde_json::Value::Object(members) => {
            for (name, member) in members {
                assert!(
                    !matches!(
                        name.as_str(),
                        "history_file" | "session_dir" | "cwd" | "skill_md"
                    ) || member.as_str().is_none_or(str::is_empty),
                    "the report carries a path field `{name}`: {whole}"
                );
                assert_no_path(member, whole);
            }
        }
        _ => {}
    }
}

#[test]
fn a_completed_sealed_conversation_hands_back_only_its_shape_on_every_surface() {
    let sandbox = Sandbox::new("sealed-completes");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let mut judge_env = passing("judge");
    judge_env.push((
        "ONEJUDGE_FAKE_HARNESS_RAW_STDERR",
        canary("judge-harness-stderr"),
    ));
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &judge_env);
    let (task, mut planted) = worker_task("");
    // What the judge wrote: its completion reason, each verdict's reason, a
    // requested assessment, and what its harness child printed.
    planted.extend(
        [
            "judge-completion",
            "judge-verdict",
            "judge-assessment",
            "judge-harness-stderr",
            "persona",
            "criterion",
            "eval-criterion",
            "assessment-request",
        ]
        .iter()
        .map(|what| canary(what)),
    );
    let yaml = split_yaml(
        &task,
        &worker,
        &judge,
        &format!(
            "user:\n  persona: \"A reviewer. {}\"\n  done_when: \"{}\"\n  max_turns: 3\n\
             evals:\n  - criterion: \"{}\"\nassessment: \"{}\"\n",
            canary("persona"),
            canary("criterion"),
            canary("eval-criterion"),
            canary("assessment-request"),
        ),
    );
    let config = sandbox.config(&yaml);

    // `--format json`: the report, and nothing on stderr.
    let json = sandbox.onejudge(&["run", &config, "--format", "json"], &[]);
    assert_eq!(json.status.code(), Some(0), "{}", streams(&json));
    assert_clean(
        "stdout under --format json",
        &String::from_utf8_lossy(&json.stdout),
    );
    assert_clean(
        "stderr under --format json",
        &String::from_utf8_lossy(&json.stderr),
    );
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_sealed_shape(&report, "completed", None);
    assert_eq!(report["verdicts"].as_array().unwrap().len(), 2, "{report}");
    assert_eq!(report["verdicts"][0]["verdict"]["value"], true, "{report}");
    // Classification and activity survive: who ran, how it ended, how long.
    let attribution = &report["telemetry"]["attribution"];
    assert_eq!(attribution[0]["ran"], "claude-code:cleared", "{report}");
    assert_eq!(attribution[0]["candidates"][0]["exit_code"], 0, "{report}");
    assert_eq!(
        report["judge_decisions"][0]["decisions"][0]["decision"], "done",
        "{report}"
    );

    // The judge read the worker in full: it is inside the same domain.
    let judged: Vec<String> = sandbox
        .prompts()
        .iter()
        .filter(|turn| turn["side"] == "judge")
        .map(|turn| turn["prompt"].as_str().unwrap().to_string())
        .collect();
    assert!(!judged.is_empty(), "no judge turn ran");
    for needle in [&planted[1], &planted[3], &planted[4]] {
        assert!(
            judged[0].contains(needle.as_str()),
            "the judge was not shown `{needle}`: {}",
            judged[0]
        );
    }
    // And where its evidence names history, it names the sealed one.
    assert!(
        judged[0].contains(&format!("oneharness history show --domain {DOMAIN} ")),
        "{}",
        judged[0]
    );

    // Everything planted reads back from the sealed report, in the domain.
    let full = unseal(&domain, &reference_of(&report));
    assert_kept(&full, &planted);
    let full: serde_json::Value = serde_json::from_str(full.trim()).unwrap();
    assert_eq!(
        full["report"]["completion_reason"],
        canary("judge-completion"),
        "the full report keeps the supervisor's explanation"
    );
    assert!(
        !full["report"]["transcript"]["messages"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the full report keeps the transcript"
    );

    // `--stream`: every event line and the terminal report.
    let stream = sandbox.onejudge(&["run", &config, "--format", "json", "--stream"], &[]);
    assert_eq!(stream.status.code(), Some(0), "{}", streams(&stream));
    assert_clean("the --stream protocol", &streams(&stream));
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&stream.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events: Vec<&serde_json::Value> = lines
        .iter()
        .filter(|line| line["type"] == "event")
        .collect();
    assert_eq!(events.len(), 2, "a tool call and its result: {lines:?}");
    assert_eq!(
        events[0]["event"],
        serde_json::json!({"kind": "tool_call", "index": events[0]["event"]["index"]}),
        "an event is that it happened, and nothing of what"
    );
    let last = lines.last().unwrap();
    assert_eq!(last["type"], "result");
    assert_sealed_shape(&last["report"], "completed", None);

    // `--format text`: each turn drawn, with no word of it.
    let text = sandbox.onejudge(&["run", &config], &[]);
    assert_eq!(text.status.code(), Some(0), "{}", streams(&text));
    let drawn = streams(&text);
    assert_clean("--format text", &drawn);
    assert!(drawn.contains("turn 1 · worker"), "{drawn}");
    assert!(drawn.contains("done: completed after 1 turn"), "{drawn}");
    assert!(
        drawn.contains(&format!("Sealed: domain {DOMAIN}")),
        "{drawn}"
    );

    // The watch store, `onejudge watch`, and the shared oneharness history.
    assert_clean("onejudge watch", &sandbox.watched("sealed-journey"));
    sandbox.assert_shared_places_are_clean();
    assert!(
        !Sandbox::read_tree(&sandbox.shared_history()).is_empty(),
        "the shared history records that the turns happened"
    );

    // The library seam an embedder drives: report, observations, summary.
    let embedded = embed(sandbox.plan(&yaml).expect("one domain"));
    assert_clean("the library seam", &embedded.everything());
    let summary = embedded.result.as_ref().expect("the run completes");
    assert!(summary.completed);
    let report = serde_json::to_value(&summary.report).unwrap();
    assert_sealed_shape(&report, "completed", None);
    assert_kept(&unseal(&domain, &reference_of(&report)), &planted);
    assert!(
        embedded
            .observations
            .iter()
            .any(|seen| seen.contains("\"type\":\"turn_opened\"")),
        "an embedder still sees the conversation move: {:?}",
        embedded.observations
    );
    assert!(
        embedded
            .observations
            .iter()
            .any(|seen| seen.contains("\"type\":\"action\"")),
        "{:?}",
        embedded.observations
    );
    // Every area the runs opened is gone with them.
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
}

/// The three ways the binary prints a run.
const FORMATS: [(&str, &[&str]); 3] = [
    ("--format json", &["--format", "json"]),
    ("--stream", &["--format", "json", "--stream"]),
    ("--format text", &[]),
];

/// What one CLI run of a sweep left behind.
struct Swept {
    output: Output,
    /// The run's terminal document as `onejudge watch` replays it: the sealed
    /// report, or the sealed failure report.
    document: serde_json::Value,
    /// The full report that document names, read back from the domain.
    full: String,
}

/// Hold everything one finished CLI run left outside the domain — its streams,
/// the watch store, what `onejudge watch` replays, the shared history — to
/// carrying no planted string and none of `forbidden`, and read its full
/// report back from the domain through the reference the watch record names.
///
/// Called straight after the run, before another can publish over the session.
#[track_caller]
fn swept_run(
    sandbox: &Sandbox,
    domain: &Domain,
    format: &str,
    output: Output,
    exit: i32,
    forbidden: &[&str],
) -> Swept {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{format}: {}",
        streams(&output)
    );
    let watched_text = sandbox.onejudge(&["watch", "sealed-journey"], &[]);
    let watched_json = sandbox.onejudge(&["watch", "sealed-journey", "--format", "json"], &[]);
    let mut surfaces = vec![
        (
            format!("stdout under {format}"),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        ),
        (
            format!("stderr under {format}"),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        (
            format!("`onejudge watch` after {format}"),
            streams(&watched_text),
        ),
        (
            format!("`onejudge watch --format json` after {format}"),
            streams(&watched_json),
        ),
    ];
    for dir in [sandbox.watch(), sandbox.shared_history()] {
        for (path, text) in Sandbox::read_tree(&dir) {
            surfaces.push((format!("{} after {format}", path.display()), text));
        }
    }
    for (surface, text) in &surfaces {
        assert_clean(surface, text);
        for words in forbidden {
            assert!(!text.contains(words), "{surface} carries `{words}`: {text}");
        }
    }
    // The watcher exits as the run did, having replayed its terminal record.
    assert_eq!(watched_json.status.code(), Some(exit), "{format}");
    let terminal: serde_json::Value = String::from_utf8_lossy(&watched_json.stdout)
        .lines()
        .last()
        .map(|line| serde_json::from_str(line).expect("a watch record"))
        .expect("the watch stream holds the run");
    let document = match terminal["type"].as_str() {
        Some("result") => terminal["report"].clone(),
        Some("failure") => terminal,
        other => panic!("{format}: the watch stream ends in {other:?}"),
    };
    let reference = reference_of(&document);
    // Each format names the same full report in its own way.
    let stdout = String::from_utf8_lossy(&output.stdout);
    let named = reference.to_string();
    match (format, exit) {
        ("--format json", _) => {
            let printed: serde_json::Value = serde_json::from_str(&stdout).expect("one document");
            assert_eq!(printed["sealed_report"], named.as_str(), "{format}");
        }
        ("--stream", 2) => assert!(
            String::from_utf8_lossy(&output.stderr).contains(&named),
            "{format}: {}",
            streams(&output)
        ),
        ("--stream", _) => {
            let lines: Vec<serde_json::Value> = stdout
                .lines()
                .map(|line| serde_json::from_str(line).expect("one NDJSON line"))
                .collect();
            for line in lines.iter().filter(|line| line["type"] != "result") {
                let mut members: Vec<&String> = line["event"].as_object().unwrap().keys().collect();
                members.sort();
                assert_eq!(members, ["index", "kind"], "{format}: {line}");
            }
            let last = lines.last().expect("the terminal line");
            assert_eq!(last["type"], "result", "{format}");
            assert_eq!(last["report"]["sealed_report"], named.as_str(), "{format}");
        }
        (_, 2) => assert!(
            streams(&output).contains("failed: "),
            "{format}: {}",
            streams(&output)
        ),
        _ => assert!(
            stdout.contains(&format!("Sealed: domain {DOMAIN} — full report {named}")),
            "{format}: {stdout}"
        ),
    }
    let full = unseal(domain, &reference);
    Swept {
        output,
        document,
        full,
    }
}

/// Run `yaml` through the binary once per format, sweeping each run as it
/// finishes; `reset` clears what a journey's doubles count between runs.
#[track_caller]
fn sweep_cli(
    sandbox: &Sandbox,
    domain: &Domain,
    yaml: &str,
    exit: i32,
    planted: &[String],
    forbidden: &[&str],
    reset: &dyn Fn(),
) -> Vec<Swept> {
    let config = sandbox.config(yaml);
    FORMATS
        .iter()
        .map(|(format, flags)| {
            reset();
            let mut args = vec!["run", config.as_str()];
            args.extend(*flags);
            let swept = swept_run(
                sandbox,
                domain,
                format,
                sandbox.onejudge(&args, &[]),
                exit,
                forbidden,
            );
            assert_kept(&swept.full, planted);
            swept
        })
        .collect()
}

/// A failed `--format json` run: exit 2, the failure document on stdout, and
/// the error on stderr — each carrying `classification` and no planted string.
#[track_caller]
fn assert_classified_failure(output: &Output, classification: &str) -> serde_json::Value {
    assert_eq!(output.status.code(), Some(2), "{}", streams(output));
    assert_clean("a failed run's streams", &streams(output));
    let failure: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("no failure document ({e}): {}", streams(output)));
    let message = failure["error"]["message"].as_str().unwrap();
    assert!(message.ends_with(classification), "{message}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .trim()
            .ends_with(classification),
        "{}",
        streams(output)
    );
    assert_eq!(failure["domain"], DOMAIN, "{failure}");
    assert_no_path(&failure, &failure);
    failure
}

/// The processes the harness turns given `ONEJUDGE_FAKE_HARNESS_ORPHAN = dir`
/// left behind them, one per turn, by the port each answers on while it runs.
#[cfg(windows)] // only the Windows teardown journey reads it
fn orphans(dir: &Path) -> Vec<u16> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
        })
        .map(|handle| support::descendant_handle(&handle).1)
        .collect()
}

/// Whether the process answering on `port` is gone within a few seconds:
/// asked from outside the tree, so it holds however it ended.
#[cfg(windows)] // only the Windows teardown journey reads it
fn ends(port: u16) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while support::descendant_is_running(port) {
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    true
}

// Windows only, because only there does a turn's end reach a process its
// harness left running: oneharness's Job Object kills every member when the
// turn's tree is dropped. On unix a turn that exits normally ends its process
// group only if a pipe is still held open, so a descendant that let go of its
// streams outlives the turn there, sealed or not.
#[cfg(windows)]
#[test]
fn a_sealed_conversation_that_ends_leaves_no_process_running_from_its_live_area() {
    let sandbox = Sandbox::new("sealed-teardown");
    let domain = sandbox.init_domain(DOMAIN);
    let live = sandbox.opener(&domain);
    let area = std::fs::canonicalize(live.path()).unwrap();
    let dirs = [
        ("worker", sandbox.root.join("worker-orphans")),
        ("judge", sandbox.root.join("judge-orphans")),
    ];
    let orphaning = |side: usize| {
        (
            "ONEJUDGE_FAKE_HARNESS_ORPHAN",
            dirs[side].1.display().to_string(),
        )
    };
    let worker = sandbox.harness_config(
        "worker.toml",
        Some(DOMAIN),
        &[DOMAIN],
        std::slice::from_ref(&orphaning(0)),
    );
    let mut judging = passing("judge");
    judging.push(orphaning(1));
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &judging);

    // A conversation that completes, and one whose worker dies after leaving its
    // process behind, before any judge is asked.
    for (case, extra, code, sides) in [
        ("completed", String::new(), 0, &["worker", "judge"][..]),
        (
            "failed",
            format!(" [[die:3:{}]]", canary("failure-words")),
            2,
            &["worker"][..],
        ),
    ] {
        for (_, dir) in &dirs {
            let _ = std::fs::remove_dir_all(dir);
            std::fs::create_dir_all(dir).unwrap();
        }
        let _ = std::fs::remove_file(sandbox.prompt_log());
        let (task, _) = worker_task(&extra);
        let yaml = split_yaml(&task, &worker, &judge, USER);
        let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{case}: {}",
            streams(&output)
        );
        assert_clean(case, &streams(&output));

        // Every turn ran in the opener's area…
        let turns = sandbox.prompts();
        for side in sides {
            assert!(
                turns.iter().any(|turn| turn["side"] == *side),
                "{case}: no {side} turn ran"
            );
        }
        for turn in &turns {
            let cwd = std::fs::canonicalize(turn["cwd"].as_str().unwrap()).unwrap();
            assert!(
                cwd.starts_with(&area),
                "{case}: a turn ran in {}",
                cwd.display()
            );
        }
        // …and left a process there, which is gone now that the conversation is.
        for (side, dir) in &dirs {
            let left = orphans(dir);
            assert_eq!(
                left.is_empty(),
                !sides.contains(side),
                "{case}: the {side} turns left {left:?}"
            );
            for port in left {
                assert!(
                    ends(port),
                    "{case}: a {side} process outlived the conversation"
                );
            }
        }
    }
    sandbox.leave();
}

#[test]
fn a_sealed_conversation_whose_harness_side_fails_names_the_side_and_its_exit_only() {
    let sandbox = Sandbox::new("sealed-harness-fails");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    let (task, mut planted) = worker_task(&format!(" [[die:3:{}]]", canary("failure-words")));
    planted.push(canary("failure-words"));
    // The reply is never given: the harness dies first.
    planted.retain(|what| what != &canary("worker-reply"));
    let yaml = split_yaml(&task, &worker, &judge, USER);

    let runs = sweep_cli(&sandbox, &domain, &yaml, 2, &planted, &[], &|| {});
    let failure = assert_classified_failure(&runs[0].output, "status=exit:3");
    // The kind is oneharness's classification of the failure, whatever it read
    // it from; the message is that, the side's label and the exit — no more.
    let classification = format!(
        "sealed side worker failed: kind={} status=exit:3",
        failure["error"]["kind"]
            .as_str()
            .expect("a classified failure")
    );
    assert_eq!(
        failure["error"]["message"],
        format!("run failed: provider error (respond): {classification}"),
        "{failure}"
    );
    let classification = classification.as_str();
    for run in &runs {
        assert!(
            streams(&run.output).contains(classification),
            "{}",
            streams(&run.output)
        );
        assert_eq!(
            run.document["error"]["message"], failure["error"]["message"],
            "every format's watch record is the same classified failure"
        );
    }

    let embedded = embed(sandbox.plan(&yaml).unwrap());
    assert_clean("the library seam", &embedded.everything());
    let Err(failure) = &embedded.result else {
        panic!("the harness side failed")
    };
    assert!(
        failure.error.to_string().ends_with(classification),
        "{}",
        failure.error
    );
    let reference = failure.sealed_report.as_ref().expect("the failure is kept");
    assert_kept(&unseal(&domain, reference), &planted);
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
}

#[test]
fn a_sealed_side_whose_credential_the_domain_refuses_fails_classified_as_billing() {
    // The domain bills by API key and the chain's first twin answers the
    // handshake as a subscription account: oneharness refuses before the
    // prompt leaves, and the run fails naming the side, classified as
    // oneharness classified it — never `auth`, since the credential is present
    // and valid. The second twin is an API-key account that would serve the
    // turn, and it is never started: a billing refusal ends the conversation
    // rather than falling through, where a quota refusal on the same chain
    // (the journey below) does fall through.
    let sandbox = Sandbox::new("sealed-billing-refused");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let starts = sandbox.root.join("starts.jsonl");
    let started = |identity: &str| {
        vec![
            (
                "ONEJUDGE_FAKE_HARNESS_START_LOG",
                starts.display().to_string(),
            ),
            ("ONEJUDGE_FAKE_HARNESS_IDENTITY", identity.to_string()),
        ]
    };
    let mut refused_account = started("first");
    refused_account.push(("ONEJUDGE_FAKE_HARNESS_ACCOUNT", "subscription".to_string()));
    let worker = sandbox.chain_config(
        "worker.toml",
        Some(DOMAIN),
        &[DOMAIN],
        &[("first", &refused_account), ("second", &started("second"))],
    );
    let mut judging = passing("judge");
    judging.extend(started("judge"));
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &judging);
    let (task, _) = worker_task("");
    let config = sandbox.config(&split_yaml(&task, &worker, &judge, USER));

    for (format, flags) in FORMATS {
        let _ = std::fs::remove_file(&starts);
        let mut args = vec!["run", config.as_str()];
        args.extend(flags);
        let run = swept_run(
            &sandbox,
            &domain,
            format,
            sandbox.onejudge(&args, &[]),
            2,
            &[],
        );
        assert!(
            streams(&run.output).contains("sealed side worker failed: kind=other"),
            "{format}: {}",
            streams(&run.output)
        );
        // No environment category onejudge names fits, so the kind is `other`;
        // what was refused reaches the attribution as oneharness spells it.
        let document = &run.document;
        assert_eq!(document["error"]["kind"], "other", "{format}: {document}");
        let attribution = document["telemetry"]["attribution"]
            .as_array()
            .expect("the failed run is attributed");
        assert_eq!(attribution.len(), 1, "{format}: one turn, {document}");
        let turn = &attribution[0];
        // The chain's one attempt is the refused twin: it is the only
        // candidate recorded, and nothing was fallen through to.
        let candidates = turn["candidates"].as_array().expect("the attempts");
        assert_eq!(candidates.len(), 1, "{format}: {document}");
        assert_eq!(
            candidates[0]["harness_id"], "claude-code:first",
            "{format}: {document}"
        );
        assert_eq!(
            candidates[0]["failure_kind"], "billing",
            "{format}: {document}"
        );
        assert_eq!(turn["ran"], "claude-code:first", "{format}: {document}");
        assert!(turn.get("fell_through").is_none(), "{format}: {document}");
        assert!(
            !document.to_string().contains("claude-code:second"),
            "{format}: the second twin is named nowhere, {document}"
        );

        // What the harness processes themselves recorded: the first twin
        // started and answered the handshake as a subscription account, and
        // that is every process of this run — not the second twin, not the
        // judge's harness.
        let recorded: Vec<serde_json::Value> = std::fs::read_to_string(&starts)
            .expect("the first twin was started")
            .lines()
            .map(|line| serde_json::from_str(line).expect("one JSON line"))
            .collect();
        assert_eq!(
            recorded,
            [
                serde_json::json!({"event": "started", "identity": "first"}),
                serde_json::json!({
                    "event": "billing-handshake", "account": "subscription", "identity": "first",
                }),
            ],
            "{format}"
        );
    }
    assert!(
        sandbox.prompts().is_empty(),
        "the prompt never left: {:?}",
        sandbox.prompts()
    );
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
}

#[test]
fn a_sealed_chain_that_falls_back_to_its_next_twin_says_only_that_it_did() {
    let sandbox = Sandbox::new("sealed-fallback");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    // The first cleared twin refuses for quota, in its own words; the second
    // serves the turn.
    let refusing = [("ONEJUDGE_FAKE_HARNESS_QUOTA", "1".to_string())];
    let worker = sandbox.chain_config(
        "worker.toml",
        Some(DOMAIN),
        &[DOMAIN],
        &[("first", &refusing), ("second", &[])],
    );
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    let (task, planted) = worker_task("");
    let yaml = split_yaml(&task, &worker, &judge, USER);
    let refusal_words = "quota exhausted";

    let runs = sweep_cli(
        &sandbox,
        &domain,
        &yaml,
        0,
        &planted,
        &[refusal_words],
        &|| {},
    );
    for run in &runs {
        assert_sealed_shape(&run.document, "completed", None);
        assert!(
            run.full.contains(refusal_words),
            "the twin's own words are kept"
        );
    }
    let report = &runs[0].document;
    let turn = &report["telemetry"]["attribution"][0];
    assert_eq!(turn["ran"], "claude-code:second", "{report}");
    assert_eq!(
        turn["fell_through"][0]["harness"], "claude-code:first",
        "{report}"
    );
    // oneharness's own classification of the refusal, as a token.
    assert_eq!(turn["fell_through"][0]["reason"], "rate-limit", "{report}");
    assert_eq!(
        turn["candidates"][0]["failure_kind"], "rate_limit",
        "{report}"
    );
    assert!(turn["candidates"][0].get("error").is_none(), "{report}");

    let embedded = embed(sandbox.plan(&yaml).unwrap());
    assert_clean("the library seam", &embedded.everything());
    assert!(!embedded.everything().contains(refusal_words));
    assert!(embedded.result.is_ok());
}

/// A plan of one harness worker and one command judge labelled `scan`.
fn scanned_yaml(task: &str, worker: &Path, scan: &[String], body: &str) -> String {
    format!(
        "task: {task:?}\nsession: sealed-journey\nprovider:\n  kind: split\n  skill:\n    \
         kind: oneharness\n    worker_config: {:?}\n  judges:\n    - kind: command\n      \
         label: scan\n      command: {scan:?}\n{body}",
        worker.display().to_string(),
    )
}

/// The strings the `scan` command judge plants, by name.
fn scan_says(what: &str) -> String {
    canary(&format!("scan-{what}"))
}

#[test]
fn a_command_judges_answer_reaches_the_sealed_worker_and_nothing_else_does() {
    let sandbox = Sandbox::new("sealed-scan-continues");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let scan = sandbox.command_judge("scan", "continue-once");
    let (task, mut planted) = worker_task("");
    planted.extend(["stderr", "message", "reason", "done-reason"].map(scan_says));
    let yaml = scanned_yaml(&task, &worker, &scan, USER);

    // The script counts its `supervisor` requests, so each run starts it afresh.
    let fresh = || {
        std::fs::remove_file(sandbox.root.join("scan.requests")).ok();
        std::fs::remove_file(sandbox.prompt_log()).ok();
    };
    let runs = sweep_cli(&sandbox, &domain, &yaml, 0, &planted, &[], &fresh);
    for run in &runs {
        assert_sealed_shape(&run.document, "completed", None);
    }
    let report = &runs[0].document;
    let decisions: Vec<&str> = report["judge_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| turn["decisions"][0]["decision"].as_str().unwrap())
        .collect();
    assert_eq!(decisions, ["continue", "done"], "{report}");
    assert_eq!(
        report["judge_decisions"][0]["decisions"][0]["judge"],
        "scan"
    );
    assert_eq!(
        report["judge_decisions"][0]["decisions"][0]["kind"],
        "command"
    );

    // The judge's message is the worker's next turn, in full: both are inside
    // the domain.
    let handed: Vec<String> = sandbox
        .prompts()
        .iter()
        .filter(|turn| turn["side"] == "worker")
        .map(|turn| turn["prompt"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(handed.len(), 2, "{handed:?}");
    assert!(handed[1].contains(&scan_says("message")), "{}", handed[1]);

    fresh();
    let embedded = embed(sandbox.plan(&yaml).unwrap());
    assert_clean("the library seam", &embedded.everything());
    assert!(embedded.result.is_ok());
}

#[test]
fn a_command_judge_that_exits_after_printing_fails_the_run_by_its_label_and_exit() {
    let sandbox = Sandbox::new("sealed-scan-exits");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let scan = sandbox.command_judge("scan", "exit");
    let (task, mut planted) = worker_task("");
    planted.extend(["stderr", "stdout"].map(scan_says));
    let yaml = scanned_yaml(&task, &worker, &scan, USER);
    let classification = "sealed side judge[scan] failed: kind=protocol status=exit:3";

    let runs = sweep_cli(&sandbox, &domain, &yaml, 2, &planted, &[], &|| {});
    let failure = assert_classified_failure(&runs[0].output, classification);
    for run in &runs {
        assert!(
            streams(&run.output).contains(classification),
            "{}",
            streams(&run.output)
        );
        assert!(
            run.document["error"]["message"]
                .as_str()
                .unwrap()
                .ends_with(classification),
            "{}",
            run.document
        );
    }
    assert_eq!(failure["error"]["kind"], "protocol", "{failure}");
    assert_eq!(
        failure["judge_decisions"][0]["decisions"][0],
        serde_json::json!({"judge": "scan", "kind": "command", "decision": "error", "reason": ""}),
        "the failed decision is on the record, without its words"
    );
    let embedded = embed(sandbox.plan(&yaml).unwrap());
    assert_clean("the library seam", &embedded.everything());
    let Err(failure) = &embedded.result else {
        panic!("the judge exited non-zero")
    };
    assert!(
        failure.error.to_string().ends_with(classification),
        "{}",
        failure.error
    );
    let reference = failure.sealed_report.as_ref().expect("the failure is kept");
    assert_kept(&unseal(&domain, reference), &planted);
}

#[test]
fn a_sealed_conversations_termination_reasons_leave_only_as_fixed_classifications() {
    let sandbox = Sandbox::new("sealed-terminations");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let (task, _) = worker_task("");

    // The judge answers `completion:false` until the turn cap.
    let finding = canary("finding");
    let unsatisfied = sandbox.harness_config(
        "unsatisfied.toml",
        Some(DOMAIN),
        &[DOMAIN],
        &[(
            "ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER",
            format!("fail:{finding}"),
        )],
    );
    let capped = split_yaml(
        &task,
        &worker,
        &unsatisfied,
        "user:\n  persona: \"A reviewer.\"\n  max_turns: 2\n",
    );
    // The same from a command judge: `completion:false` with a message of its
    // own, every time it is asked, until the cap.
    let nagging = scanned_yaml(
        &task,
        &worker,
        &sandbox.command_judge("scan", "continue"),
        "user:\n  persona: \"A reviewer.\"\n  max_turns: 2\n",
    );
    // The judge judges the work incomplete and names no next instruction, in
    // words of its own: the run settles on them.
    let settled = scanned_yaml(
        &task,
        &worker,
        &sandbox.command_judge("scan", "no-instruction"),
        USER,
    );

    for (case, yaml, completion, settlement, kept) in [
        (
            "the turn limit",
            &capped,
            "turn-limit",
            None,
            vec![finding.clone()],
        ),
        (
            "a command judge to the turn limit",
            &nagging,
            "turn-limit",
            None,
            ["message", "reason", "stderr"].map(scan_says).to_vec(),
        ),
        (
            "a settlement",
            &settled,
            "not-completed",
            Some("no-instruction"),
            vec![scan_says("settle-reason"), scan_says("stderr")],
        ),
    ] {
        let fresh = || {
            std::fs::remove_file(sandbox.root.join("scan.requests")).ok();
            std::fs::remove_file(sandbox.prompt_log()).ok();
        };
        let runs = sweep_cli(&sandbox, &domain, yaml, 1, &kept, &[], &fresh);
        for run in &runs {
            assert_sealed_shape(&run.document, completion, settlement);
        }
        let full: serde_json::Value = serde_json::from_str(runs[0].full.trim()).unwrap();
        match settlement {
            Some(_) => assert!(
                full["report"]["settled_reason"]
                    .as_str()
                    .unwrap()
                    .contains(&kept[0]),
                "{case}: the full report keeps the settlement's reason"
            ),
            // Every turn the cap allowed was taken, each on the judge's message.
            None => {
                let worker_turns = sandbox
                    .prompts()
                    .iter()
                    .filter(|turn| turn["side"] == "worker")
                    .count();
                assert_eq!(worker_turns, 2, "{case}");
                assert!(full["report"]["completion_reason"].is_null(), "{case}");
            }
        }

        fresh();
        let embedded = embed(sandbox.plan(yaml).unwrap());
        assert_clean(case, &embedded.everything());
        let summary = embedded
            .result
            .as_ref()
            .expect("the run ends with a report");
        assert!(!summary.completed, "{case}");
        assert_sealed_shape(
            &serde_json::to_value(&summary.report).unwrap(),
            completion,
            settlement,
        );
    }
}

/// A hold far longer than any journey waits, so a turn that ended early ended
/// because something ended it.
const HOLD_MS: u64 = 30_000;

/// Run a sealed, controlled conversation whose worker turn is held by `hold`
/// (given the marker file it touches), with `send` delivering a note once that
/// marker exists; hand back what the embedder saw and the sender's answer.
#[cfg(unix)] // only the interrupt journeys use it
fn noted(
    sandbox: &Sandbox,
    hold: impl FnOnce(&Path) -> String,
    send: impl FnOnce(&onejudge::Notes, &Path) -> Result<onejudge::Accepted, onejudge::Undelivered>
        + Send
        + 'static,
) -> (
    Embedded,
    Result<onejudge::Accepted, onejudge::Undelivered>,
    Vec<String>,
) {
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    let held = sandbox.root.join("turn.held");
    let (task, mut planted) = worker_task(&format!(
        " {} [[redirect-reply:{}]] [[think:the last activity]]",
        hold(&held),
        canary("replacement-reply")
    ));
    planted.push(canary("note"));
    let yaml = format!(
        "task: {task:?}\nsession: sealed-journey\nprovider:\n  kind: split\n  skill:\n    \
         kind: oneharness\n    stream: true\n    control: true\n    worker_config: {:?}\n  judge:\n    \
         kind: oneharness\n    judge_config: {:?}\n{USER}",
        worker.display().to_string(),
        judge.display().to_string(),
    );
    let (notes, inbox) = onejudge::Notes::channel();
    let sending = std::thread::spawn({
        let held = held.clone();
        move || send(&notes, &held)
    });
    let observed = activity_observed(&held);
    let embedded = embed_watched(sandbox.plan(&yaml).unwrap().with_notes(inbox), |seen| {
        if matches!(seen, Observation::Action(action) if action.event.kind == "reasoning") {
            std::fs::write(&observed, b"seen\n").unwrap();
        }
    });
    (embedded, sending.join().unwrap(), planted)
}

/// Written once the engine has read the worker's last scripted activity, which
/// can be after the worker's turn published `held`.
#[cfg(unix)] // only the interrupt journeys use it
fn activity_observed(held: &Path) -> PathBuf {
    held.with_extension("observed")
}

fn release(held: &Path) {
    let mut name = held.as_os_str().to_owned();
    name.push(".release");
    std::fs::write(PathBuf::from(name), b"go\n").unwrap();
}

/// The interrupts a sealed report kept: each with the request onejudge sent
/// and oneharness's answer.
#[cfg(unix)] // only the interrupt journeys use it
fn kept_interrupts(full: &str) -> Vec<serde_json::Value> {
    let full: serde_json::Value = serde_json::from_str(full.trim()).unwrap();
    full["interrupts"].as_array().cloned().unwrap_or_default()
}

#[test]
#[cfg(unix)] // interrupts a live turn over oneharness's control socket, a unix socket
fn an_interrupt_delivered_into_a_sealed_turn_leaves_nothing_of_the_turn_or_the_note() {
    let sandbox = Sandbox::new("sealed-interrupt-delivered");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let (embedded, answer, mut planted) = noted(
        &sandbox,
        |held| format!("[[worker-dwell:{HOLD_MS}:{}]]", held.display()),
        |notes, held| {
            support::await_path(held, "the worker's turn never opened");
            notes
                .send(onejudge::Note::to(
                    onejudge::Addressee::Worker,
                    canary("note"),
                ))
                .map_err(onejudge::Undelivered::from)
        },
    );
    // The note redirected the live turn, inside the live area.
    assert_eq!(
        answer,
        Ok(onejudge::Accepted::Interrupted {
            party: onejudge::Party::Worker
        })
    );
    planted.push(canary("replacement-reply"));
    // The interrupted turn never gave its own reply.
    planted.retain(|what| what != &canary("worker-reply"));

    assert_clean("the library seam", &embedded.everything());
    let summary = embedded
        .result
        .as_ref()
        .expect("the redirected run completes");
    let report = serde_json::to_value(&summary.report).unwrap();
    assert_sealed_shape(&report, "completed", None);
    // Control was open, and that is all the report says of it.
    assert_eq!(report["control_unavailable"], "sealed", "{report}");

    let full = unseal(&domain, &reference_of(&report));
    // The interrupted turn's own harness child printed on both streams.
    assert_kept(&full, &planted);
    let interrupts = kept_interrupts(&full);
    assert_eq!(interrupts.len(), 1, "{interrupts:?}");
    assert_eq!(interrupts[0]["party"], "worker");
    assert!(
        interrupts[0]["request"]
            .to_string()
            .contains(&canary("note")),
        "the frame onejudge sent is kept: {}",
        interrupts[0]
    );
    assert!(
        interrupts[0]["response"]
            .as_str()
            .unwrap()
            .contains("Served"),
        "{}",
        interrupts[0]
    );
    sandbox.assert_shared_places_are_clean();
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
}

#[test]
#[cfg(unix)] // interrupts a live turn over oneharness's control socket, a unix socket
fn an_interrupt_a_sealed_turn_refuses_leaves_nothing_of_the_refusal() {
    let sandbox = Sandbox::new("sealed-interrupt-refused");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    // The turn has answered and the run is still alive, its socket listening:
    // the redirect reaches oneharness and is refused, and the note waits.
    // What the turn changed on disk arrives after the refusal, and is no activity
    // to offer the note again at.
    let (embedded, answer, planted) = noted(
        &sandbox,
        |held| {
            format!("[[await-snapshot]][[shell:echo changed> changed.txt]][[linger-after-result:{HOLD_MS}:{}]]", held.display())
        },
        |notes, held| {
            support::await_path(held, "the worker's turn never ended");
            // A refused note is offered again at the turn's next activity, so
            // one sent while some is still unread would be refused twice.
            support::await_path(
                &activity_observed(held),
                "the worker's activity never arrived",
            );
            let offer = notes
                .offer(onejudge::Note::to(
                    onejudge::Addressee::Worker,
                    canary("note"),
                ))
                .map_err(onejudge::Undelivered::from)?;
            std::thread::sleep(std::time::Duration::from_millis(500));
            release(held);
            offer.wait().map_err(onejudge::Undelivered::from)
        },
    );
    // What the sender reads back of a completed sealed conversation is that it
    // completed: the supervisor's reason stays in the domain.
    match &answer {
        Ok(onejudge::Accepted::JudgedWith { completion_reason }) => {
            assert_eq!(completion_reason, "completed");
        }
        Ok(onejudge::Accepted::AtTurnEnd { .. }) => {}
        other => panic!("the refused note was never delivered: {other:?}"),
    }
    assert_clean("the note's answer", &format!("{answer:?}"));

    assert_clean("the library seam", &embedded.everything());
    assert!(
        embedded
            .observations
            .iter()
            .any(|seen| seen.contains("files_changed")),
        "the turn's file change reached the observer"
    );
    let summary = embedded.result.as_ref().expect("the run completes");
    let report = serde_json::to_value(&summary.report).unwrap();
    assert_sealed_shape(&report, "completed", None);

    let full = unseal(&domain, &reference_of(&report));
    assert_kept(&full, &planted);
    let interrupts = kept_interrupts(&full);
    assert_eq!(interrupts.len(), 1, "{interrupts:?}");
    assert!(
        interrupts[0]["response"]
            .as_str()
            .unwrap()
            .contains("Refused"),
        "the refusal is kept in the domain: {}",
        interrupts[0]
    );
    sandbox.assert_shared_places_are_clean();
}

/// The names `LiveArea::child_env()` hands a child, read off a throwaway area:
/// the domain's variable and the one the area travels in, which nothing here
/// spells.
fn live_variables(domain: &Domain) -> (String, String) {
    let probe = domain.open_live("probe").expect("a throwaway area");
    let env = probe.child_env();
    probe.close().unwrap();
    assert_eq!(env[0].0, "ONEHARNESS_DOMAIN");
    (env[0].0.clone(), env[1].0.clone())
}

/// One value of `name` in a command judge's recorded environment.
fn recorded_env(sandbox: &Sandbox, judge: &str, name: &str) -> Option<String> {
    std::fs::read_to_string(sandbox.root.join(format!("{judge}.env")))
        .expect("the command judge ran")
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")).map(str::to_string))
}

/// The first request a command judge was handed.
fn first_request(sandbox: &Sandbox, judge: &str) -> serde_json::Value {
    let requests = std::fs::read_to_string(sandbox.root.join(format!("{judge}.requests")))
        .expect("the command judge was asked");
    serde_json::from_str(requests.lines().next().expect("one request")).unwrap()
}

/// The members of a request frame, sorted.
fn members(request: &serde_json::Value) -> Vec<String> {
    let mut members: Vec<String> = request.as_object().unwrap().keys().cloned().collect();
    members.sort_unstable();
    members
}

/// A sealed plan whose harness worker, harness judge and command judge each
/// record the live area they were started in.
fn recording_panel(sandbox: &Sandbox, domain: &Domain, sealed: bool, mode: &str) -> String {
    let (_, area) = live_variables(domain);
    let logged = (
        "ONEJUDGE_FAKE_HARNESS_LOG_ENV",
        format!("ONEHARNESS_DOMAIN,{area}"),
    );
    let (named, declared): (Option<&str>, &[&str]) = if sealed {
        (Some(DOMAIN), &[DOMAIN])
    } else {
        (None, &[])
    };
    let worker = sandbox.harness_config(
        "worker.toml",
        named,
        declared,
        std::slice::from_ref(&logged),
    );
    let mut judging = passing("review");
    judging.push(logged);
    let review = sandbox.harness_config("review.toml", named, declared, &judging);
    let scan = sandbox.command_judge("scan", mode);
    let (task, _) = worker_task("");
    format!(
        "task: {task:?}\nsession: sealed-journey\nprovider:\n  kind: split\n  skill:\n    \
         kind: oneharness\n    worker_config: {:?}\n  judges:\n    - kind: oneharness\n      \
         label: review\n      judge_config: {:?}\n    - kind: command\n      label: scan\n      \
         command: {scan:?}\n{USER}",
        worker.display().to_string(),
        review.display().to_string(),
    )
}

/// The live area each harness turn of a journey ran in, by side.
fn harness_areas(sandbox: &Sandbox, area: &str) -> Vec<(String, Option<String>)> {
    sandbox
        .prompts()
        .iter()
        .map(|turn| {
            (
                turn["side"].as_str().unwrap().to_string(),
                turn["env"][area].as_str().map(str::to_string),
            )
        })
        .collect()
}

#[test]
fn a_sealed_conversation_uses_the_live_area_it_inherits_and_leaves_it_in_place() {
    let sandbox = Sandbox::new("sealed-live-inherited");
    let domain = sandbox.init_domain(DOMAIN);
    let (_, area) = live_variables(&domain);
    let yaml = recording_panel(&sandbox, &domain, true, "complete");
    // The opener's own area, holding the worktree, handed down the only way one
    // is.
    let opened: LiveArea = sandbox.opener(&domain);
    let here = opened.path().display().to_string();

    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", streams(&output));
    assert_clean("stdout and stderr", &streams(&output));

    // Both harness sides and the command judge ran in the opener's area.
    let areas = harness_areas(&sandbox, &area);
    assert!(areas.iter().any(|(side, _)| side == "worker"), "{areas:?}");
    assert!(areas.iter().any(|(side, _)| side == "judge"), "{areas:?}");
    for (side, ran_in) in &areas {
        assert_eq!(ran_in.as_deref(), Some(here.as_str()), "the {side} side");
    }
    assert_eq!(
        recorded_env(&sandbox, "scan", &area).as_deref(),
        Some(here.as_str())
    );
    // And it is still there, with nothing opened beside it.
    assert!(opened.path().is_dir(), "the inherited area was removed");
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
    sandbox.leave();
}

#[test]
fn a_sealed_conversation_whose_worktree_is_outside_its_live_area_is_refused_before_any_turn() {
    let sandbox = Sandbox::new("sealed-live-outside");
    let domain = sandbox.init_domain(DOMAIN);
    let (domain_variable, area) = live_variables(&domain);
    let yaml = recording_panel(&sandbox, &domain, true, "complete");
    let refusal = format!(
        "onejudge: sealed conversation cannot run in domain `{DOMAIN}`: its worktree is outside \
         the live area it would run in; run it from a worktree inside the area its opener holds"
    );
    let started = sandbox.root.join("scan.started");
    let none_ran = |case: &str| {
        assert!(
            sandbox.prompts().is_empty(),
            "{case}: a harness was started"
        );
        assert!(!started.exists(), "{case}: the command judge was started");
        assert!(
            live_areas(&sandbox, DOMAIN).is_empty(),
            "{case}: an area was left"
        );
    };

    // No area handed down: the one onejudge opens is fresh, so no worktree is
    // inside it, and oneharness would refuse every turn run outside it.
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml)], &[]);
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), refusal);
    assert_clean("stdout and stderr", &streams(&output));
    none_ran("no area handed down");

    // The library seam: the typed refusal, and this process's environment left
    // as it was — however the worktree is spelled. On Windows that includes the
    // verbatim `\\?\` prefix `canonicalize` hands back, which the comparison
    // has to see through on the worktree's side as well as the area's.
    let mut spellings = vec![("as written", sandbox.worktree().display().to_string())];
    if cfg!(windows) {
        let verbatim = std::fs::canonicalize(sandbox.worktree())
            .unwrap()
            .display()
            .to_string();
        assert!(verbatim.starts_with(r"\\?\"), "{verbatim}");
        spellings.push(("verbatim", verbatim));
    }
    for (spelling, dir) in spellings {
        let mut plan = sandbox.plan(&yaml).unwrap();
        plan.conversation.skill.dir = dir;
        match embed(plan).result {
            Err(RunFailure {
                error: CliError::Seal(onejudge::SealError::WorktreeOutsideLiveArea { domain }),
                ..
            }) => assert_eq!(domain, DOMAIN, "{spelling}"),
            other => panic!(
                "{spelling}: a sealed conversation ran outside its area: {:?}",
                other.map(|summary| summary.completed)
            ),
        }
        none_ran(&format!(
            "the library seam, the worktree spelled {spelling}"
        ));
        assert!(
            std::env::var_os(&area).is_none(),
            "{spelling}: the area was left exported"
        );
        assert!(std::env::var_os(&domain_variable).is_none(), "{spelling}");
    }

    // An area handed down that the worktree is not inside: refused the same
    // way, and the opener's area left as it was handed.
    let elsewhere = domain.open_live("elsewhere").expect("the opener's area");
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml)], &elsewhere.child_env());
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), refusal);
    assert!(elsewhere.path().is_dir(), "the inherited area was removed");
    elsewhere.close().unwrap();
    none_ran("an area the worktree is outside");
}

#[test]
fn a_command_judge_of_a_sealed_panel_judges_inside_the_domain() {
    let sandbox = Sandbox::new("sealed-panel");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let (domain_variable, area) = live_variables(&domain);

    // `completion:false` hands the worker its message verbatim, the run goes
    // on, and `completion:true` completes it.
    let yaml = recording_panel(&sandbox, &domain, true, "continue-once");
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", streams(&output));
    // No byte of the script's stdout or stderr reached onejudge's own streams.
    assert_clean("onejudge's streams", &streams(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_sealed_shape(&report, "completed", None);
    let scanned: Vec<&str> = report["judge_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| {
            turn["decisions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|decision| decision["judge"] == "scan")
                .expect("the command judge decided every turn")["decision"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(scanned, ["continue", "done"], "{report}");
    let handed: Vec<String> = sandbox
        .prompts()
        .iter()
        .filter(|turn| turn["side"] == "worker")
        .map(|turn| turn["prompt"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(handed.len(), 2, "{handed:?}");
    assert!(handed[1].contains(&scan_says("message")), "{}", handed[1]);

    // The script was started as the harness sides were: in the domain, in the
    // conversation's live area.
    assert_eq!(
        recorded_env(&sandbox, "scan", &domain_variable).as_deref(),
        Some(DOMAIN)
    );
    let harness = harness_areas(&sandbox, &area);
    let ran_in = recorded_env(&sandbox, "scan", &area).expect("the script was given the area");
    assert!(
        harness
            .iter()
            .all(|(_, area)| area.as_deref() == Some(ran_in.as_str())),
        "{harness:?} against {ran_in}"
    );
    for turn in sandbox.prompts() {
        assert_eq!(turn["env"]["ONEHARNESS_DOMAIN"], DOMAIN);
    }
    // And its request is the protocol's own: compared below with the one the
    // same script is handed unsealed.
    let sealed_request = first_request(&sandbox, "scan");
    assert_eq!(sealed_request["op"], "supervisor");
    let full = unseal(&domain, &reference_of(&report));
    assert_kept(
        &full,
        &["stderr", "message", "reason", "done-reason"].map(scan_says),
    );

    // A non-zero exit, or an answer that is not the protocol's, fails the run
    // with a classified error naming the judge.
    for (mode, classification, kept) in [
        (
            "exit",
            "sealed side judge[scan] failed: kind=protocol status=exit:3",
            scan_says("stdout"),
        ),
        (
            "malformed",
            "sealed side judge[scan] failed: kind=protocol",
            scan_says("malformed-answer"),
        ),
    ] {
        let yaml = recording_panel(&sandbox, &domain, true, mode);
        let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
        let failure = assert_classified_failure(&output, classification);
        assert_eq!(failure["error"]["kind"], "protocol", "{mode}: {failure}");
        assert_kept(
            &unseal(&domain, &reference_of(&failure)),
            &[kept, scan_says("stderr")],
        );
    }
    assert!(live_areas(&sandbox, DOMAIN).is_empty());

    std::fs::remove_file(sandbox.root.join("scan.requests")).unwrap();
    // Unsealed, the same panel with the same command judge behaves as before:
    // its message reaches the worker, its report keeps its words, and a failure
    // quotes the script's own stderr.
    sandbox.leave();
    std::fs::remove_file(sandbox.prompt_log()).unwrap();
    let yaml = recording_panel(&sandbox, &domain, false, "continue-once");
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", streams(&output));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        report.get("domain").is_none() && report.get("sealed_report").is_none(),
        "{report}"
    );
    assert!(
        report.to_string().contains(&scan_says("message")),
        "an unsealed report keeps the judge's message: {report}"
    );
    assert_eq!(recorded_env(&sandbox, "scan", &domain_variable), None);
    assert_eq!(recorded_env(&sandbox, "scan", &area), None);
    // The same frame, member for member: a sealed conversation adds no field.
    assert_eq!(
        members(&first_request(&sandbox, "scan")),
        members(&sealed_request)
    );
    let yaml = recording_panel(&sandbox, &domain, false, "exit");
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(&scan_says("stderr")),
        "an unsealed failure quotes the script: {}",
        streams(&output)
    );
}

#[test]
fn a_sealed_judge_whose_answer_never_parses_settles_the_run_without_quoting_it() {
    let sandbox = Sandbox::new("sealed-unparseable");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let prose = canary("unparseable answer in no shape");
    let judge = sandbox.harness_config(
        "judge.toml",
        Some(DOMAIN),
        &[DOMAIN],
        &[("ONEJUDGE_FAKE_HARNESS_JUDGE_ANSWER", format!("raw:{prose}"))],
    );
    let (task, _) = worker_task("");
    let yaml = split_yaml(&task, &worker, &judge, USER);

    let runs = sweep_cli(
        &sandbox,
        &domain,
        &yaml,
        1,
        std::slice::from_ref(&prose),
        &[],
        &|| {},
    );
    for run in &runs {
        // Each re-ask is announced on stderr, as a count and nothing of the answer.
        let warned = String::from_utf8_lossy(&run.output.stderr);
        assert!(
            warned.contains("did not parse; asking again (re-ask 1 of"),
            "{warned}"
        );
        assert_sealed_shape(&run.document, "not-completed", Some("unparseable"));
    }
    let full: serde_json::Value = serde_json::from_str(runs[0].full.trim()).unwrap();
    assert!(
        full["report"]["settled_reason"]
            .as_str()
            .unwrap()
            .contains(&prose),
        "the full report keeps the answer the run settled on"
    );
}

#[test]
fn a_note_sent_after_a_sealed_conversation_completed_is_refused_without_its_reason() {
    let sandbox = Sandbox::new("sealed-note-late");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    let (task, _) = worker_task("");
    let (notes, inbox) = onejudge::Notes::channel();
    let embedded = embed(
        sandbox
            .plan(&split_yaml(&task, &worker, &judge, USER))
            .unwrap()
            .with_notes(inbox),
    );
    assert!(embedded.result.is_ok());
    // Undelivered is still an error a sender can act on; why the conversation
    // completed is the supervisor's prose, and stays where it was written.
    let refused = notes
        .send(onejudge::Note::to(
            onejudge::Addressee::Worker,
            "one more thing",
        ))
        .map_err(onejudge::Undelivered::from);
    assert_eq!(
        refused,
        Err(onejudge::Undelivered::ConversationCompleted {
            completion_reason: "completed".into()
        })
    );
}

#[test]
fn a_sealed_plan_is_refused_before_any_turn_when_its_domain_cannot_hold_it() {
    let sandbox = Sandbox::new("sealed-unusable");
    let domain = sandbox.init_domain(DOMAIN);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    let (task, _) = worker_task("");
    let none_ran = |case: &str| {
        assert!(
            sandbox.prompts().is_empty(),
            "{case}: a harness was started"
        );
        assert!(live_areas(&sandbox, DOMAIN).is_empty(), "{case}");
    };

    // A side that would run its turn in a spawned oneharness, which prints the
    // outward shape alone: the conversation's judge could read nothing.
    for (case, field) in [
        (
            "a named binary",
            format!("bin: {:?}", doubles::oneharness_cli()),
        ),
        (
            "the mock responder",
            "mock_harness: [claude-code]".to_string(),
        ),
    ] {
        let yaml = format!(
            "task: {task:?}\nprovider:\n  kind: split\n  skill:\n    kind: oneharness\n    \
             {field}\n    worker_config: {:?}\n  judge:\n    kind: oneharness\n    \
             judge_config: {:?}\n{USER}",
            worker.display().to_string(),
            judge.display().to_string(),
        );
        let output = sandbox.onejudge(&["run", &sandbox.config(&yaml)], &[]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{case}: {}",
            streams(&output)
        );
        assert!(
            streams(&output).contains("a sealed conversation runs oneharness in process"),
            "{case}: {}",
            streams(&output)
        );
        none_ran(case);
    }

    // A side whose configuration cannot be read has no domain anyone can name.
    let missing = sandbox.root.join("no-such-judge.toml");
    let output = sandbox.onejudge(
        &[
            "run",
            &sandbox.config(&split_yaml(&task, &worker, &missing, USER)),
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert!(
        streams(&output).contains(
            "the oneharness configuration of side judge[oneharness] could not be read, so the \
             conversation cannot be shown to hold one domain"
        ),
        "{}",
        streams(&output)
    );
    none_ran("an unreadable side");

    // A plan that names a domain its own sides do not resolve to.
    let yaml = split_yaml(&task, &worker, &judge, USER);
    let mut plan = sandbox.plan(&yaml).unwrap();
    assert_eq!(plan.domain.as_deref(), Some(DOMAIN));
    // A sealed conversation is never compacted while idle: that runs outside
    // it, after its live area is gone.
    assert!(!plan.idle_compaction().is_configured());
    plan.domain = Some(OTHER.to_string());
    let Err(failure) = embed(plan).result else {
        panic!("the plan and its sides disagree")
    };
    assert!(
        failure.error.to_string().contains(&format!(
            "the plan names domain `{OTHER}`, but its sides resolve to domain `{DOMAIN}`"
        )),
        "{}",
        failure.error
    );
    none_ran("a contradicted plan");

    // A plan that names none is still sealed by what its sides resolve to.
    sandbox.opener(&domain);
    let mut plan = sandbox.plan(&yaml).unwrap();
    plan.domain = None;
    let summary = embed(plan).result.expect("the conversation runs sealed");
    assert_eq!(summary.report.domain.as_deref(), Some(DOMAIN));
    assert!(summary.report.transcript.messages.is_empty());
    std::fs::remove_file(sandbox.prompt_log()).unwrap();
    sandbox.leave();

    // A domain whose key is gone: nowhere to keep the full report, so no turn.
    std::fs::remove_file(sandbox.root.join(format!("{DOMAIN}.key"))).unwrap();
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml)], &[]);
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        format!("onejudge: sealed conversation cannot use domain `{DOMAIN}`: key")
    );
    none_ran("an unusable key");
}

#[test]
fn conversations_of_one_process_share_the_area_it_inherited_and_leave_it_in_place() {
    let sandbox = Sandbox::new("sealed-one-process");
    let domain = sandbox.init_domain(DOMAIN);
    let (_, area) = live_variables(&domain);
    let logged = ("ONEJUDGE_FAKE_HARNESS_LOG_ENV", area.clone());
    let worker = sandbox.harness_config(
        "worker.toml",
        Some(DOMAIN),
        &[DOMAIN],
        std::slice::from_ref(&logged),
    );
    let mut judging = passing("judge");
    judging.push(logged);
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &judging);
    let held = sandbox.root.join("first.held");
    let opened = sandbox.opener(&domain);

    // The first conversation holds its worker's turn open, inside the area
    // this process inherited. Controlled, because only a controlled turn's
    // stdin stays open for the hold to watch.
    let first = sandbox
        .plan(&format!(
            "task: {:?}\nsession: first\nprovider:\n  kind: split\n  skill:\n    kind: oneharness\n    \
             stream: true\n    control: true\n    worker_config: {:?}\n  judge:\n    kind: oneharness\n    \
             judge_config: {:?}\n{USER}",
            format!("[[worker-dwell:{HOLD_MS}:{}]] [[reply:first]]", held.display()),
            worker.display().to_string(),
            judge.display().to_string(),
        ))
        .unwrap();
    let running =
        std::thread::spawn(move || embed(first).result.ok().map(|summary| summary.completed));
    support::await_path(&held, "the first conversation's turn never opened");
    assert!(
        live_areas(&sandbox, DOMAIN).is_empty(),
        "an area was opened beside the inherited one"
    );

    // A second, sealed in the same domain, runs in the same area beside it and
    // leaves it for the conversation still running there.
    let second = sandbox
        .plan(&split_yaml("[[reply:second]]", &worker, &judge, USER))
        .unwrap();
    assert!(
        embed(second)
            .result
            .expect("the second conversation runs")
            .completed
    );
    assert!(opened.path().is_dir(), "the shared area was closed early");
    let here = opened.path().display().to_string();
    for (side, ran_in) in harness_areas(&sandbox, &area) {
        assert_eq!(ran_in.as_deref(), Some(here.as_str()), "the {side} side");
    }

    // The last conversation out leaves the inherited area as it found it: open,
    // and still the one this process was handed.
    release(&held);
    assert_eq!(running.join().unwrap(), Some(true));
    assert!(opened.path().is_dir(), "the inherited area was removed");
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
    assert_eq!(
        std::env::var(&area).ok(),
        opened
            .child_env()
            .into_iter()
            .find_map(|(name, value)| (name == area).then_some(value))
    );
    sandbox.leave();
}

#[test]
fn a_sealed_conversation_does_not_export_its_area_over_a_running_unsealed_one() {
    let sandbox = Sandbox::new("sealed-beside-unsealed");
    sandbox.init_domain(DOMAIN);
    let open = sandbox.harness_config("open.toml", None, &[], &passing("judge"));
    let sealed = sandbox.harness_config("sealed.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    let held = sandbox.root.join("unsealed.held");
    let unsealed = sandbox
        .plan(&split_yaml(
            &format!(
                "[[worker-dwell:{HOLD_MS}:{}]] [[reply:unsealed]]",
                held.display()
            ),
            &open,
            &open,
            USER,
        ))
        .unwrap();
    let running = std::thread::spawn(move || embed(unsealed).result.ok().map(|s| s.completed));
    support::await_path(&held, "the unsealed conversation's turn never opened");

    let plan = sandbox
        .plan(&split_yaml("[[reply:sealed]]", &sealed, &sealed, USER))
        .unwrap();
    match embed(plan).result {
        Err(RunFailure {
            error: CliError::Seal(onejudge::SealError::BesideUnsealed { requested }),
            ..
        }) => assert_eq!(requested, DOMAIN),
        other => panic!(
            "a live area was exported over a running conversation: {:?}",
            other.map(|s| s.completed)
        ),
    }
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
    assert!(std::env::var_os("ONEHARNESS_DOMAIN").is_none());

    // The unsealed conversation ends as it would have, and the process is free:
    // the sealed plan now opens its own area, and is refused there only because
    // its worktree is not inside it — the area removed, nothing exported.
    release(&held);
    assert_eq!(running.join().unwrap(), Some(true));
    let plan = sandbox
        .plan(&split_yaml("[[reply:sealed]]", &sealed, &sealed, USER))
        .unwrap();
    match embed(plan).result {
        Err(RunFailure {
            error: CliError::Seal(onejudge::SealError::WorktreeOutsideLiveArea { domain }),
            ..
        }) => assert_eq!(domain, DOMAIN),
        other => panic!(
            "a sealed conversation ran outside its area: {:?}",
            other.map(|s| s.completed)
        ),
    }
    assert!(live_areas(&sandbox, DOMAIN).is_empty());
    assert!(std::env::var_os("ONEHARNESS_DOMAIN").is_none());
}

#[test]
fn a_sealed_run_whose_domain_stops_holding_it_fails_without_handing_back_a_report() {
    let sandbox = Sandbox::new("sealed-store-lost");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let (task, _) = worker_task("");
    let key = sandbox.root.join(format!("{DOMAIN}.key"));
    // The key oneharness created, set aside as it was created, to be put back
    // once the journey needs a store again.
    let spare = sandbox.root.join(format!("{DOMAIN}.key.spare"));
    std::fs::copy(&key, &spare).unwrap();
    // A judge that passes the work and, as it does, takes the domain's key away:
    // the conversation finishes with nowhere to keep its full report.
    let thief = vec![
        doubles::scripted_command().to_string(),
        "take-key".to_string(),
        key.display().to_string(),
        canary("thief-reason"),
    ];
    let yaml = scanned_yaml(&task, &worker, &thief, USER);
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml), "--format", "json"], &[]);
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert_clean("stdout and stderr", &streams(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        format!("onejudge: sealed conversation cannot use domain `{DOMAIN}`: key")
    );
    // No report in any shape: a shape with no full copy behind it is not one.
    let failure: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(failure.get("transcript").is_none(), "{failure}");
    assert!(failure.get("sealed_report").is_none(), "{failure}");
    assert_no_path(&failure, &failure);
    sandbox.assert_shared_places_are_clean();
    assert!(
        live_areas(&sandbox, DOMAIN).is_empty(),
        "the area outlived the failure"
    );

    // An opener's area that is no longer one: refused before any turn.
    sandbox.leave();
    std::fs::rename(&spare, &key).unwrap();
    std::fs::remove_file(sandbox.prompt_log()).unwrap();
    let gone = domain.open_live("gone").unwrap();
    let handed = gone.child_env();
    gone.close().unwrap();
    let output = sandbox.onejudge(&["run", &sandbox.config(&yaml)], &handed);
    assert_eq!(output.status.code(), Some(2), "{}", streams(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        format!("onejudge: sealed conversation cannot use domain `{DOMAIN}`: invalid")
    );
    assert!(sandbox.prompts().is_empty(), "a harness was started");
}

/// A spawn hook that names one group for every process it is offered, and
/// remembers which ops it was offered.
#[derive(Default)]
struct Grouping {
    offered: std::sync::Mutex<Vec<String>>,
}

impl onejudge::SpawnHook for Grouping {
    fn spawned(
        &self,
        _child: &std::process::Child,
        context: &onejudge::SpawnContext<'_>,
    ) -> std::io::Result<Option<String>> {
        self.offered.lock().unwrap().push(context.op.to_string());
        Ok(Some("embedder-group".to_string()))
    }
}

#[test]
fn a_sealed_plans_spawn_hook_is_offered_its_command_judge_and_no_harness() {
    let sandbox = Sandbox::new("sealed-hook");
    let domain = sandbox.init_domain(DOMAIN);
    sandbox.opener(&domain);
    let yaml = recording_panel(&sandbox, &domain, true, "complete");
    let hook = std::sync::Arc::new(Grouping::default());
    let embedded = embed(sandbox.plan(&yaml).unwrap().with_spawn_hook(hook.clone()));
    // The harness turns still ran in process, where their content is: the judge
    // read the worker.
    let summary = embedded.result.as_ref().expect("the sealed run completes");
    assert!(summary.completed);
    assert!(sandbox.prompts().iter().any(|turn| turn["side"] == "judge"));
    // What the hook was offered is the command judge's process, and its group is
    // reported without the program it ran.
    let offered = hook.offered.lock().unwrap().clone();
    assert!(
        !offered.is_empty() && offered.iter().all(|op| op == "supervisor"),
        "{offered:?}"
    );
    let processes = &summary.report.processes;
    assert_eq!(processes.len(), offered.len(), "{processes:?}");
    for process in processes {
        assert_eq!(process.group.as_deref(), Some("embedder-group"));
        assert_eq!(process.judge.as_deref(), Some("scan"));
        assert_eq!(process.program, "");
    }
    assert_clean("the library seam", &embedded.everything());
}

/// The answer of one `oneharness interrupt` a journey ran against a sealed turn.
#[cfg(unix)] // only the interrupt journeys use it
struct Interrupted {
    interrupt: Output,
    run: Output,
}

/// Run the binary on a sealed, controlled conversation inside the opener's
/// live area `live`, hold its worker turn with `hold`, and — once the marker
/// that turn touches exists — interrupt it from a separate process with the
/// real `oneharness interrupt`, itself inside the same area. `after` runs once
/// the interrupt has answered.
#[cfg(unix)] // only the interrupt journeys use it
fn interrupt_cli(
    sandbox: &Sandbox,
    live: &LiveArea,
    flags: &[&str],
    hold: &str,
    after: impl FnOnce(&Path),
) -> (Interrupted, Vec<String>) {
    let worker = sandbox.harness_config("worker.toml", Some(DOMAIN), &[DOMAIN], &[]);
    let judge = sandbox.harness_config("judge.toml", Some(DOMAIN), &[DOMAIN], &passing("judge"));
    // What the separate interrupt process discovers the domain from.
    std::fs::copy(
        sandbox.harness_config("declared.toml", None, &[DOMAIN], &[]),
        sandbox.worktree().join("oneharness.toml"),
    )
    .unwrap();
    let held = sandbox.root.join("turn.held");
    let mut released = held.as_os_str().to_owned();
    released.push(".release");
    for stale in [
        held.clone(),
        PathBuf::from(released),
        sandbox.root.join("worker.log"),
    ] {
        std::fs::remove_file(stale).ok();
    }
    let (task, planted) = worker_task(&format!(
        " [[{hold}:{HOLD_MS}:{}]] [[redirect-reply:{}]] [[worker-log:{}]]",
        held.display(),
        canary("replacement-reply"),
        sandbox.root.join("worker.log").display()
    ));
    let config = sandbox.config(&format!(
        "task: {task:?}\nsession: sealed-journey\nprovider:\n  kind: split\n  skill:\n    \
         kind: oneharness\n    stream: true\n    control: true\n    worker_config: {:?}\n  judge:\n    \
         kind: oneharness\n    judge_config: {:?}\n{USER}",
        worker.display().to_string(),
        judge.display().to_string(),
    ));
    let inside: Vec<(String, String)> = live.child_env();
    let mut args = vec!["run", config.as_str()];
    args.extend(flags);
    let running = sandbox
        .command(&args, &inside)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the onejudge binary starts");
    support::await_path(&held, "the worker's turn never reached its hold");

    let mut interrupt = Command::new(doubles::oneharness_cli());
    interrupt
        .args([
            "interrupt",
            "--session",
            "sealed-journey-skill",
            "--session-dir",
        ])
        .arg(live.path().join("session"))
        .arg("--cwd")
        .arg(sandbox.worktree())
        .args(["--input", &canary("external-redirect"), "--format", "json"])
        .current_dir(sandbox.worktree());
    for (key, _) in std::env::vars() {
        if key.starts_with("ONEHARNESS_") {
            interrupt.env_remove(key);
        }
    }
    interrupt
        .envs(sandbox.env())
        .envs(inside.iter().map(|(k, v)| (k, v)));
    let interrupt = interrupt.output().expect("oneharness interrupt runs");
    after(&held);
    let run = running.wait_with_output().expect("the run ends");
    (Interrupted { interrupt, run }, planted)
}

#[test]
#[cfg(unix)] // interrupts a live turn over oneharness's control socket, a unix socket
fn a_sealed_cli_turn_interrupted_from_outside_prints_nothing_of_it_in_any_format() {
    let sandbox = Sandbox::new("sealed-cli-interrupt");
    let domain = sandbox.init_domain(DOMAIN);
    for (format, flags) in FORMATS {
        let live = sandbox.opener(&domain);
        let (interrupted, mut planted) =
            interrupt_cli(&sandbox, &live, flags, "worker-dwell", |_| {});
        // The redirect was delivered into the live turn, and its own answer
        // says so and nothing of the turn.
        assert_eq!(
            interrupted.interrupt.status.code(),
            Some(0),
            "{format}: {}",
            streams(&interrupted.interrupt)
        );
        assert_clean(
            "oneharness interrupt's streams",
            &streams(&interrupted.interrupt),
        );
        planted.push(canary("replacement-reply"));
        planted.retain(|what| what != &canary("worker-reply"));

        let swept = swept_run(&sandbox, &domain, format, interrupted.run, 0, &[]);
        assert_sealed_shape(&swept.document, "completed", None);
        assert_eq!(swept.document["control_unavailable"], "sealed", "{format}");
        // The interrupted turn's harness child printed on both of its streams,
        // and answered the replacement turn: all of it is in the domain.
        assert_kept(&swept.full, &planted);
        // The turn really was replaced: the harness logged the abort, and the
        // redirect as the prompt of the turn that followed.
        let logged = std::fs::read_to_string(sandbox.root.join("worker.log")).unwrap();
        assert!(logged.contains("\"aborted\""), "{format}: {logged}");
        assert!(
            logged.contains(&canary("external-redirect")),
            "{format}: {logged}"
        );
        // onejudge never held the redirect's text — another process sent it —
        // so it is oneharness that keeps it, sealed under the turn's history.
        let turn = swept.document["telemetry"]["attribution"][0]["candidates"][0]["history_id"]
            .as_str()
            .expect("the worker turn's history id");
        let history = unseal(
            &domain,
            &format!("{DOMAIN}:history/{turn}").parse().unwrap(),
        );
        assert_kept(&history, &[canary("external-redirect")]);
        sandbox.leave();
    }
}

#[test]
#[cfg(unix)] // interrupts a live turn over oneharness's control socket, a unix socket
fn a_sealed_cli_turn_that_refuses_an_interrupt_prints_nothing_of_it_in_any_format() {
    let sandbox = Sandbox::new("sealed-cli-interrupt-refused");
    let domain = sandbox.init_domain(DOMAIN);
    for (format, flags) in FORMATS {
        let live = sandbox.opener(&domain);
        // The turn has answered and the run is still alive: there is no turn
        // in flight to replace, so the redirect is refused.
        let (interrupted, planted) =
            interrupt_cli(&sandbox, &live, flags, "linger-after-result", release);
        assert_eq!(
            interrupted.interrupt.status.code(),
            Some(1),
            "{format}: {}",
            streams(&interrupted.interrupt)
        );
        assert_clean(
            "oneharness interrupt's streams",
            &streams(&interrupted.interrupt),
        );
        assert!(
            !streams(&interrupted.interrupt).contains(&live.path().display().to_string()),
            "the refusal names the live area"
        );

        let swept = swept_run(&sandbox, &domain, format, interrupted.run, 0, &[]);
        assert_sealed_shape(&swept.document, "completed", None);
        assert_kept(&swept.full, &planted);
        sandbox.leave();
    }
}
