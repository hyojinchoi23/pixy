#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
export MOCK_LLM_PORT="${MOCK_LLM_PORT:-47431}"
health="http://127.0.0.1:$MOCK_LLM_PORT/health"

lock="${TMPDIR:-/tmp}/pixy-mock-llm-$MOCK_LLM_PORT.lock"
waited=0
until mkdir "$lock" 2>/dev/null; do
	owner="$(cat "$lock/pid" 2>/dev/null || true)"
	if [ -n "$owner" ] && ! kill -0 "$owner" 2>/dev/null; then
		rm -rf "$lock"
		continue
	fi
	if [ "$waited" -ge "${MOCK_LLM_WAIT_SECONDS:-1800}" ]; then
		echo "mock-llm port $MOCK_LLM_PORT is still in use after ${waited}s (lock $lock)" >&2
		exit 1
	fi
	sleep 2
	waited=$((waited + 2))
done
echo $$ > "$lock/pid"
trap 'rm -rf "$lock"' EXIT

if curl --noproxy '*' -sI --max-time 1 "$health" >/dev/null 2>&1; then
	echo "mock-llm port $MOCK_LLM_PORT already has a server outside this lock" >&2
	exit 1
fi

if [ -s "$HOME/.nvm/nvm.sh" ] && [ -f "$root/.nvmrc" ]; then
	node_dir="$HOME/.nvm/versions/node/v$(cat "$root/.nvmrc")/bin"
	if [ -x "$node_dir/node" ]; then
		export PATH="$node_dir:$PATH"
	fi
fi

mock_server="$root/tools/mock-llm/server.mjs"
[ "${MOCK_LLM_MODE:-}" = pixy ] && mock_server="$root/tools/mock-llm/pixy-server.mjs"
node "$mock_server" >"${MOCK_LLM_SERVER_LOG:-/dev/null}" 2>&1 &
mock_pid=$!
trap 'kill "$mock_pid" 2>/dev/null || true; rm -rf "$lock"' EXIT

ready=false
for _ in $(seq 1 50); do
	if ! kill -0 "$mock_pid" 2>/dev/null; then
		break
	fi
	if curl --noproxy '*' -fsS --max-time 0.1 "$health" >/dev/null 2>&1; then
		ready=true
		break
	fi
	sleep 0.1
done

if ! kill -0 "$mock_pid" 2>/dev/null; then
	echo "mock-llm process exited before it was ready" >&2
	exit 1
fi
if [ "$ready" != true ]; then
	echo "mock-llm health check timed out on port $MOCK_LLM_PORT" >&2
	exit 1
fi

"$@"
