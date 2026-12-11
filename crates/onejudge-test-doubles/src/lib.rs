//! The deterministic test doubles every onejudge suite drives as real
//! subprocesses, and the one way those suites find them.
//!
//! The doubles are this crate's `[[bin]]`s (`src/bin/`). A suite in another
//! package cannot name them through `env!("CARGO_BIN_EXE_…")` — Cargo sets those
//! only for the bins of the package that owns the test — so [`echo_provider`]
//! and its siblings resolve the freshly built executable instead: from
//! `ONEJUDGE_TEST_DOUBLES_DIR` when the gate names the directory it built them
//! into, and otherwise from the profile directory the running test binary itself
//! was built into, which is where `cargo build -p onejudge-test-doubles` (the
//! `onejudge-test-doubles:build` target every consuming `test` depends on) puts
//! them.
//!
//! [`support`] holds the helpers more than one suite needs. Never published.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub mod support;

#[doc(hidden)]
pub use ctor as __ctor;

/// Installs, in the test binary it is invoked in, a process-start hook running
/// [`support::remove_inherited_oneharness_environment`] — once, before `main`,
/// so before the harness starts a test thread and before any test builds a
/// provider or engine. Invoke it once at the top of each suite's test file.
///
/// A constructor rather than a call at the top of each test, because a test
/// that builds a provider without that call would silently read the
/// operator's overrides again, and because a test removing variables while
/// another thread of the same binary reads them is a data race under a plain
/// `cargo test`.
#[macro_export]
macro_rules! isolate_oneharness_environment {
    () => {
        #[$crate::__ctor::ctor(crate_path = $crate::__ctor)]
        unsafe fn __onejudge_isolate_oneharness_environment() {
            $crate::support::remove_inherited_oneharness_environment();
        }
    };
}

/// The environment variable naming the directory the doubles were built into.
/// The coverage run sets it: its suites are built into the instrumented target
/// directory, while the doubles stay the uninstrumented ones
/// `onejudge-test-doubles:build` produced.
pub const DOUBLES_DIR_ENV: &str = "ONEJUDGE_TEST_DOUBLES_DIR";

/// Whole milliseconds replacing how long the fake harness's `codex app-server`
/// stays up once it has no connection left. Shared by the double that reads it
/// and the journeys that set it, so the two cannot name different variables.
/// `CODEX_`-prefixed because that is what oneharness's pool keeps of a
/// dispatch's environment when it launches a shared server.
pub const CODEX_IDLE_EXIT_ENV: &str = "CODEX_ONEJUDGE_FAKE_IDLE_EXIT_MS";

/// `onejudge-echo-provider`: speaks the `CommandProvider` JSON-lines protocol.
pub fn echo_provider() -> &'static str {
    double("onejudge-echo-provider")
}

/// `onejudge-fake-oneharness`: emulates `oneharness run --format json`.
pub fn fake_oneharness() -> &'static str {
    double("onejudge-fake-oneharness")
}

/// `onejudge-fake-harness`: a harness CLI for the in-process engine to spawn.
pub fn fake_harness() -> &'static str {
    double("onejudge-fake-harness")
}

/// The released oneharness CLI, built beside the deterministic doubles.
pub fn oneharness_cli() -> &'static str {
    double("onejudge-oneharness-cli")
}

/// `onejudge-fake-llmlint`: stands in for the `llmlint` CLI.
pub fn fake_llmlint() -> &'static str {
    double("onejudge-fake-llmlint")
}

/// `onejudge-scripted-command`: a command judge, a marking wrapper, and the
/// other stand-ins a journey would otherwise write as a shell script.
pub fn scripted_command() -> &'static str {
    double("onejudge-scripted-command")
}

/// The `onejudge` CLI, built into the same profile directory as the running
/// test binary: by `onejudge:build`, or instrumented beside the suite under
/// coverage, so the lines it runs count toward the library's floor.
pub fn onejudge_cli() -> &'static str {
    resolve(&profile_dir(), "onejudge")
}

fn double(name: &str) -> &'static str {
    let dir = std::env::var_os(DOUBLES_DIR_ENV).map_or_else(profile_dir, PathBuf::from);
    resolve(&dir, name)
}

// llmlint: ignore-block[no_panics_on_recoverable_errors] test support linked only by the suites' test binaries of this `publish = false` crate: each panic is the failed assertion the calling test reports, naming what was missing, exactly as an `assert!` in the test would; a `Result` here would only move the same `unwrap` into every journey that calls it.
/// `<target>/<profile>`: the running test binary lives in its `deps/`.
fn profile_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("the running test binary has a path");
    exe.parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| panic!("{} is not under <target>/<profile>/deps", exe.display()))
        .to_path_buf()
}

/// The built executable `name` under `dir`, as the `&'static str` the
/// `env!("CARGO_BIN_EXE_…")` it replaces was. Resolved once per name and kept,
/// so the few hundred journeys that ask share one allocation each.
///
/// # Panics
///
/// When it has not been built: a stale or missing binary would make a journey
/// assert against the wrong program, so it fails naming the build instead.
fn resolve(dir: &Path, name: &str) -> &'static str {
    static RESOLVED: OnceLock<Mutex<HashMap<PathBuf, &'static str>>> = OnceLock::new();
    let path = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let mut resolved = RESOLVED.get_or_init(Mutex::default).lock().unwrap();
    if let Some(found) = resolved.get(&path) {
        return found;
    }
    assert!(
        path.is_file(),
        "{} is not built — run the suite through its Nx `test` target (`just test-e2e`, \
         `just check`), which builds it first, or build it with \
         `cargo build -p onejudge-test-doubles` / `cargo build -p onejudge --features cli --bin onejudge`",
        path.display()
    );
    let found: &'static str = Box::leak(path.display().to_string().into_boxed_str());
    resolved.insert(path, found);
    found
}
// llmlint: ignore-end[no_panics_on_recoverable_errors]
