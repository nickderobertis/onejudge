//! Helpers shared by the integration suites that drive a **cancellation** across
//! the real subprocess boundary: the scratch paths the test doubles publish
//! through, the liveness check that asks a leaked harness stand-in from *outside*
//! the process tree whether it is still alive, and the POSIX half of the
//! embedder-owned grouping a [`onejudge::SpawnHook`] exists to give back.
//!
//! `onejudge-e2e` drives these against the engine, `onejudge-cli-e2e` against a
//! `onejudge::cli::Plan` — the same defect reached through the two entry
//! points a consumer has, so the helpers live in the crate both suites already
//! depend on rather than being copied into each.

// llmlint: ignore-block[no_panics_on_recoverable_errors] test support linked only by the suites' test binaries of this `publish = false` crate: each panic is the failed assertion the calling test reports, naming what was missing, exactly as an `assert!` in the test would; a `Result` here would only move the same `unwrap` into every journey that calls it.
/// This process's own directory under `<target>/tmp` — the directory Cargo hands
/// an integration test as `CARGO_TARGET_TMPDIR`, derived at run time because that
/// variable is set only while compiling the test itself, never this library.
///
/// Private to the process because concurrent runs of one test binary over one
/// target dir otherwise share every scratch file: one process's hold marker
/// satisfied another's wait for its own turn to open, and each removed the
/// other's files as "an earlier run's". The leaf is the pid plus the time the
/// process first asked, so a reused pid never lands in a dead process's
/// directory, and nothing ever removes a directory it did not create.
pub fn scratch_dir() -> std::path::PathBuf {
    static DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let exe = std::env::current_exe().expect("the running test binary has a path");
        let target = exe
            .ancestors()
            .nth(3)
            .unwrap_or_else(|| panic!("{} is not under <target>/<profile>/deps", exe.display()));
        let since_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after 1970");
        let dir = target.join("tmp").join(format!(
            "p{}-{}",
            std::process::id(),
            since_epoch.as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("creating {}: {e}", dir.display()));
        dir
    })
    .clone()
}

/// A unique path under this process's integration-test tmp dir, removed if it
/// survived an earlier use in this process.
pub fn scratch_path(name: &str) -> std::path::PathBuf {
    let path = scratch_dir().join(name);
    let _ = std::fs::remove_file(&path);
    // …and the coverage marker published beside it, so an earlier run's marker can
    // never satisfy this run's `assert_profile_is_detached`.
    let _ = std::fs::remove_file(format!("{}.profile", path.display()));
    path
}

/// A private scratch directory whose `store_within` subdirectory can really
/// address a control socket on **this** platform, created empty and handed back
/// canonicalized.
///
/// A unix socket address is capped at `sockaddr_un.sun_path` — 108 bytes on
/// Linux, 104 on the macOS/BSD lineage — and the platform temp dir does not cost
/// the same everywhere. Linux's is `/tmp` (5 bytes); macOS's is
/// `/var/folders/<ab>/<30-char hash>/T` (49, and 56 once resolved through
/// `/private`), which can leave a store nested under it with no budget left to
/// spell a socket name in. So the root is **measured** rather than assumed, and
/// the first candidate that can carry a socket wins — on Linux that is always
/// the first one, leaving its behaviour byte-identical.
///
/// Two details make the measurement the same one the run will make. It is taken
/// **canonicalized**, because that is the address oneharness finally checks (its
/// own `socket_path` docs call out `/tmp` → `/private/tmp` as the case that
/// lengthens an address after it is built). And it asks for a name long enough to
/// force the digest fallback: a store that can address `<digest>.sock` can
/// address *every* session name, since `socket_file_name` abbreviates any longer
/// one to exactly that.
///
/// The pid keeps two checkouts running the same test apart.
#[cfg(unix)]
fn addressable_store_root(leaf: &str, store_within: &[&str]) -> std::path::PathBuf {
    // `/tmp` is the fallback rather than the default so that a host which points
    // `TMPDIR` somewhere deliberately (a sandbox, a tmpfs) keeps being honoured
    // whenever its budget genuinely stretches to a socket.
    let mut candidates = vec![std::env::temp_dir()];
    if !candidates
        .iter()
        .any(|root| root == std::path::Path::new("/tmp"))
    {
        candidates.push("/tmp".into());
    }

    let mut refusal = None;
    for root in candidates {
        let dir = root.join(leaf);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the session store is creatable");
        let canonical = dir
            .canonicalize()
            .expect("a directory this process just created resolves");
        let store = store_within
            .iter()
            .fold(canonical.clone(), |path, part| path.join(part));
        match oneharness_core::domain::control::socket_path(&store, &"n".repeat(256)) {
            Ok(_) => return canonical,
            Err(too_long) => {
                let _ = std::fs::remove_dir_all(&dir);
                refusal = Some(too_long);
            }
        }
    }
    panic!(
        "no temp root on this host can address a control socket for `{leaf}`: {}",
        refusal.expect("at least one candidate root is always measured")
    );
}

/// A unique, empty oneharness **session store** for a controlled run: the
/// directory its handle and its `control/<name>.sock` live under. Never the
/// platform default, which is the developer's own store.
///
/// Deliberately NOT under the target tmp dir like every other scratch path:
/// a target dir nested under a worktree path blows the socket-address budget
/// before the socket name is even appended. See [`addressable_store_root`] for
/// the budget and how the root is chosen against it.
#[cfg(unix)]
pub fn control_store(name: &str) -> std::path::PathBuf {
    // The socket lands directly in this directory's `control/`, so the store is
    // the root itself.
    addressable_store_root(&format!("oj-{name}-{}", std::process::id()), &[])
}

/// Point this test process's **session store** at a private directory, and hand
/// back the store root a controlled run will now use.
///
/// Named for the mutation rather than the value: the load-bearing half is the
/// `XDG_STATE_HOME` it sets, and one caller wants only that.
///
/// The in-process seam gives a caller no way to choose the store — oneharness
/// resolves it from the platform state directory — so the only lever is that
/// directory itself, and `XDG_STATE_HOME` is what resolves it on unix. Safe to
/// set here because the suite runs under `cargo nextest`, which gives every test
/// its own process; and necessary, because the alternative is the developer's own
/// store, where a `control/<session>.sock` keyed only by session name would
/// collide between two checkouts running the same journey.
///
/// Rooted outside the target tmp dir, and measured, for the reason
/// [`addressable_store_root`] gives — doubly so here, because oneharness nests
/// its store a further `oneharness/sessions` under the state home, and that
/// nesting is what pushed a macOS runner's address to 120 bytes against a
/// 104-byte budget.
#[cfg(unix)]
pub fn use_private_session_store(name: &str) -> std::path::PathBuf {
    let store_within = ["oneharness", "sessions"];
    let home = addressable_store_root(
        &format!("oj-state-{name}-{}", std::process::id()),
        &store_within,
    );
    std::env::set_var("XDG_STATE_HOME", &home);
    store_within.iter().fold(home, |path, part| path.join(part))
}

/// The `<pid> <port>` the double's harness stand-in published once it was live.
pub fn descendant_handle(path: &std::path::Path) -> (u32, u16) {
    let raw = std::fs::read_to_string(path).expect("the harness stand-in published its handle");
    let (pid, port) = raw
        .trim()
        .split_once(' ')
        .expect("handle is `<pid> <port>`");
    (
        pid.parse().expect("a pid"),
        port.parse().expect("a liveness port"),
    )
}

/// Whether the harness stand-in is still answering on its liveness port — asked
/// from outside the process tree, so it holds however the process died.
pub fn descendant_is_running(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(200),
    )
    .is_ok()
}

/// Block until `path` exists, failing loudly rather than hanging.
pub fn await_path(path: &std::path::Path, why: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !path.exists() {
        assert!(std::time::Instant::now() < deadline, "{why}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Assert the detached process that published `artifact` was started with its
/// coverage profile redirected **out of this run's merge set**.
///
/// Every such process records the `LLVM_PROFILE_FILE` it really inherited beside
/// the handle, socket, or sink it publishes (`<artifact>.profile`), written before
/// that artifact so reading it is never a race. A spawn site that forgot the
/// redirect therefore fails here — instead of corrupting a release gate's profile
/// merge weeks later, on a run where every test passed.
pub fn assert_profile_is_detached(artifact: &std::path::Path) {
    let marker = std::path::PathBuf::from(format!("{}.profile", artifact.display()));
    await_path(
        &marker,
        "the detached process never recorded the coverage profile it inherited",
    );
    let recorded = std::fs::read_to_string(&marker).expect("the profile marker is readable");
    let recorded = std::path::PathBuf::from(recorded.trim());
    assert!(
        recorded.parent() == Some(std::env::temp_dir().as_path()),
        "the detached process inherited `{}`, not the temp path it must write to: \
         its spawn site is missing `detached_profile()`",
        recorded.display()
    );
    // Under `cargo llvm-cov` the test process names the merge set itself, so the
    // check can be made against the real directory rather than only the intent.
    if let Ok(ours) = std::env::var("LLVM_PROFILE_FILE") {
        let merge_set = std::path::PathBuf::from(&ours);
        assert_ne!(
            recorded.parent(),
            merge_set.parent(),
            "the detached process writes its profile into the very set `cargo \
             llvm-cov` merges ({ours}), which is the race that fails releases"
        );
    }
}

// llmlint: ignore-end[no_panics_on_recoverable_errors]

/// An embedder-owned group per spawned process: onejudge's child becomes its own
/// POSIX process-group leader, so its pid *is* the group id, and everything it
/// goes on to spawn inherits the group. This is the POSIX half of what a Windows
/// embedder does with a job object.
#[cfg(unix)]
#[derive(Default)]
pub struct OwnedProcessGroups {
    /// The group id of every process the hook placed, in spawn order.
    pub groups: std::sync::Mutex<Vec<u32>>,
}

#[cfg(unix)]
impl onejudge::SpawnHook for OwnedProcessGroups {
    fn spawning(
        &self,
        command: &mut std::process::Command,
        _context: &onejudge::SpawnContext<'_>,
    ) -> std::io::Result<()> {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
        Ok(())
    }

    fn spawned(
        &self,
        child: &std::process::Child,
        _context: &onejudge::SpawnContext<'_>,
    ) -> std::io::Result<Option<String>> {
        self.groups
            .lock()
            .map_err(|_| std::io::Error::other("a journey panicked holding the group list"))?
            .push(child.id());
        Ok(Some(format!("pgid:{}", child.id())))
    }
}

/// Terminate an embedder-owned process group the way a `cancel --kill` does:
/// unconditionally, to every member, including descendants the group leader is no
/// longer around to reap.
#[cfg(unix)]
// llmlint: ignore-block[no_panics_on_recoverable_errors] test support linked only by the suites' test binaries of this `publish = false` crate: each panic is the failed assertion the calling test reports, naming what was missing, exactly as an `assert!` in the test would; a `Result` here would only move the same `unwrap` into every journey that calls it.
pub fn kill_group(pgid: u32) {
    let pid = i32::try_from(pgid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .expect("a real pid");
    let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
}
// llmlint: ignore-end[no_panics_on_recoverable_errors]

/// Whether `pid` still names a live (or unreaped) process.
#[cfg(unix)]
pub fn process_exists(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// The prefix of every variable oneharness reads as a configuration layer.
pub const ONEHARNESS_ENV_PREFIX: &str = "ONEHARNESS_";

/// Remove every `ONEHARNESS_*` variable this process inherited, so the suites'
/// journeys run on the configuration their fixtures write and on nothing else.
///
/// oneharness reads its environment as the layer above every config file. A
/// dispatch host exports `ONEHARNESS_HISTORY`, `ONEHARNESS_HISTORY_DIR`,
/// `ONEHARNESS_HISTORY_POINTER_FILE` and `ONEHARNESS_HISTORY_LABELS`, which
/// override a fixture's `history` settings — a pointer journey then reads no
/// pointer — and send every fake session a journey records into that host's real
/// run history. Every other `ONEHARNESS_*` override decides a journey the same
/// way, so all of them go; [`crate::DOUBLES_DIR_ENV`] is not one of them and stays.
///
/// Called by the hook [`crate::isolate_oneharness_environment!`] installs, never
/// from a test body: it mutates the process environment, which is only sound
/// before another thread can read it. A fixture that wants an override sets it
/// afterwards, on its own process or on the child it spawns.
pub fn remove_inherited_oneharness_environment() {
    let inherited: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| {
            key.to_str()
                .is_some_and(|key| key.starts_with(ONEHARNESS_ENV_PREFIX))
        })
        .collect();
    for key in inherited {
        std::env::remove_var(key);
    }
}

/// Run `git <args>` in `dir` under an identity of its own, reading no
/// configuration of the host's, and return its stdout.
///
/// # Panics
/// When Git cannot be run or refuses.
pub fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let nowhere = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=onejudge test"])
        .args(["-c", "user.email=test@example.invalid"])
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", nowhere)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap_or_else(|e| panic!("could not run git {args:?}: {e}"));
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A one-pixel PNG whose bytes are `tag`'s own: the tag follows the image's end,
/// where no decoder reads, so every tag is a distinct file of one valid picture.
#[must_use]
pub fn png(tag: &str) -> Vec<u8> {
    const PIXEL: &[u8] = &[
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
        0, 0, 1, 0, 0, 0, 1, 8, 0, 0, 0, 0, 0x3a, 0x7e, 0x9b, 0x55, 0, 0, 0, 10, b'I', b'D', b'A',
        b'T', 0x78, 0x9c, 0x63, 0x60, 0, 0, 0, 2, 0, 1, 0x48, 0xaf, 0xa4, 0x71, 0, 0, 0, 0, b'I',
        b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];
    [PIXEL, tag.as_bytes()].concat()
}
