#!/usr/bin/env bats
# scripts/check-history-isolation.sh, `just test-history-isolation`: the e2e
# journeys under a dispatch host's oneharness history overrides. `just` is a
# double standing in for `just test-e2e`: it records the history environment of
# each run and does to the operator's history whatever the test scripts, so each
# way a journey can leak is driven without building the suites (the real run is
# the `history-isolation` CI job).

load support/helpers
bats_require_minimum_version 1.5.0

setup() {
    use_doubles
    TREE="$BATS_TEST_TMPDIR/tree"
    link "$TREE" scripts/check-history-isolation.sh
    export RUNS="$BATS_TEST_TMPDIR/runs" LEAK="" FAIL_WHEN=""
    # Writes the leak $LEAK names on the run whose ONEHARNESS_HISTORY is
    # $LEAK_WHEN; fails the run whose ONEHARNESS_HISTORY is $FAIL_WHEN.
    double just <<'EOF'
printf '%s|%s|%s|%s|%s|%s\n' "$*" "$PWD" "$ONEHARNESS_HISTORY" "$ONEHARNESS_HISTORY_DIR" \
    "$ONEHARNESS_HISTORY_POINTER_FILE" "$ONEHARNESS_HISTORY_LABELS" >>"$RUNS"
if [ "$ONEHARNESS_HISTORY" = "${LEAK_WHEN:-}" ]; then
    case "$LEAK" in
    session)
        mkdir -p "$ONEHARNESS_HISTORY_DIR/project"
        echo '{"type":"run-started"}' >"$ONEHARNESS_HISTORY_DIR/project/onejudge-skill.jsonl"
        ;;
    pointer) echo '{"session":"onejudge-skill"}' >>"$ONEHARNESS_HISTORY_POINTER_FILE" ;;
    esac
fi
[ "$ONEHARNESS_HISTORY" != "$FAIL_WHEN" ] || { echo "journey failed" >&2; exit 101; }
EOF
}

# field N — field N of every recorded run, one per line.
field() {
    cut -d'|' -f"$1" "$RUNS"
}

check() {
    run --separate-stderr "$TREE/scripts/check-history-isolation.sh"
}

@test "the journeys run twice, history on then off, under every operator override outside the workspace" {
    check

    [ "$status" -eq 0 ]
    [ "$output" = "history-isolation: no journey read or wrote the operator's oneharness history" ]
    [ "$(field 1 | sort -u)" = test-e2e ]
    [ "$(field 2 | sort -u)" = "$(cd "$TREE" && pwd -P)" ]
    [ "$(field 3 | tr '\n' ' ')" = "true false " ]
    history_dir="$(field 4 | sort -u)"
    pointer_file="$(field 5 | sort -u)"
    [ "$(wc -l <<<"$history_dir")" -eq 1 ] && [ "$(wc -l <<<"$pointer_file")" -eq 1 ]
    case "$history_dir/" in "$TREE"/* | "$ROOT"/*) false ;; esac
    case "$pointer_file" in "$TREE"/* | "$ROOT"/*) false ;; esac
    [ "$(field 6 | sort -u)" = "operator.run=history-isolation,operator.scope=node" ]
    # The operator's history is the check's own scratch, removed when it ends.
    [ ! -e "$history_dir" ] && [ ! -e "$pointer_file" ]
}

@test "a session written into the operator's history directory fails the check, naming it" {
    LEAK=session LEAK_WHEN=false check

    [ "$status" -eq 1 ]
    [[ "$stderr" == *"with ONEHARNESS_HISTORY=false the journeys wrote into the operator's history:"* ]]
    [[ "$stderr" == *"/history/project/onejudge-skill.jsonl"* ]]
    [[ "$stderr" == *"isolate_oneharness_environment!"* ]]
}

@test "a record appended to the operator's pointer file fails the check, quoting it" {
    LEAK=pointer LEAK_WHEN=true check

    [ "$status" -eq 1 ]
    [[ "$stderr" == *"with ONEHARNESS_HISTORY=true the journeys wrote into the operator's history:"* ]]
    [[ "$stderr" == *'pointer: {"session":"onejudge-skill"}'* ]]
    # It stops at the first leak rather than running the second mode over it.
    [ "$(field 3)" = true ]
}

@test "a journey failing under the overrides fails the check, naming the mode to rerun" {
    FAIL_WHEN=false check

    [ "$status" -eq 1 ]
    [[ "$stderr" == *"journey failed"* ]]
    [[ "$stderr" == *"a journey failed under the operator's overrides with ONEHARNESS_HISTORY=false"* ]]
    [[ "$stderr" == *"\`ONEHARNESS_HISTORY=false just test-e2e\`"* ]]
}

@test "an operator history the check would place inside the workspace is refused before any journey runs" {
    mkdir -p "$TREE/tmp"

    TMPDIR="$TREE/tmp" check

    [ "$status" -eq 1 ]
    [[ "$stderr" == *"is inside the workspace; point TMPDIR outside"* ]]
    [ ! -e "$RUNS" ]
}
