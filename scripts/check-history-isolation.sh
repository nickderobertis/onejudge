#!/usr/bin/env bash
# The e2e journeys (`just test-e2e`: onejudge-e2e and onejudge-cli-e2e) run as
# they would inside a dispatch whose host exports its oneharness history
# overrides, once with history on and once with it off. Fails when a journey
# fails, or when the host's history directory or pointer file — both outside
# the workspace — gains a record.
#
#   scripts/check-history-isolation.sh
#
# The suites remove every inherited `ONEHARNESS_*` variable at process start
# (`onejudge_test_doubles::isolate_oneharness_environment!`); this is what holds
# them to that, since a journey passing on a clean environment proves nothing
# about an operator's.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workspace="$(pwd -P)"

outside="$(mktemp -d "${TMPDIR:-/tmp}/onejudge-history-isolation.XXXXXX")"
outside="$(cd "$outside" && pwd -P)"
trap 'rm -rf "$outside"' EXIT
case "$outside/" in
    "$workspace"/*)
        echo "history-isolation: the operator's history ($outside) is inside the workspace; point TMPDIR outside $workspace" >&2
        exit 1
        ;;
esac
history_dir="$outside/history"
pointer_file="$outside/pointers.jsonl"
mkdir "$history_dir"
: >"$pointer_file"

for history in true false; do
    if ! ONEHARNESS_HISTORY="$history" \
        ONEHARNESS_HISTORY_DIR="$history_dir" \
        ONEHARNESS_HISTORY_POINTER_FILE="$pointer_file" \
        ONEHARNESS_HISTORY_LABELS="operator.run=history-isolation,operator.scope=node" \
        just test-e2e; then
        echo "history-isolation: a journey failed under the operator's overrides with ONEHARNESS_HISTORY=$history; its failure is above — rerun \`ONEHARNESS_HISTORY=$history just test-e2e\` to reproduce" >&2
        exit 1
    fi
    leaked="$(find "$history_dir" -mindepth 1 -type f)"
    if [ -n "$leaked" ] || [ -s "$pointer_file" ]; then
        {
            echo "history-isolation: with ONEHARNESS_HISTORY=$history the journeys wrote into the operator's history:"
            [ -z "$leaked" ] || printf '  %s\n' "$leaked"
            [ ! -s "$pointer_file" ] || sed 's/^/  pointer: /' "$pointer_file"
            echo "a suite test file is missing \`onejudge_test_doubles::isolate_oneharness_environment!();\`, or a journey re-exports an ONEHARNESS_HISTORY* value it inherited"
        } >&2
        exit 1
    fi
done
echo "history-isolation: no journey read or wrote the operator's oneharness history"
