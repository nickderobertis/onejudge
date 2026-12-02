//! The released oneharness CLI shell, without replacing its parser or engine.
//! Only the harness configured by the journey is a test double.
//!
//! Parsed as the released binary's own `main` parses — through `Invocation`, so
//! the `session` verbs (`session context`) are reached as well as every `Cli`
//! command.
fn main() {
    oneharness_core::io::app_server::serve_sweeper_if_requested();
    let invocation = oneharness::Invocation::parse_or_exit();
    std::process::exit(oneharness::dispatch_invocation(invocation));
}
