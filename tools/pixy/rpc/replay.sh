#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
driver=(node "$root/tools/pixy/rpc/driver.mjs")
recordings="$root/tests/pi-parity/rpc-cases"
mode="${1:-}"

case "$mode" in
	record)
		[[ $# -eq 1 ]] || exit 2
		command=(node "$root/packages/coding-agent/dist/bundle/cli.js")
		;;
	check)
		shift
		if [[ ${1:-} == --pixy ]]; then
			driver+=(--pixy)
			shift
		fi
		[[ $# -ge 2 && $1 == -- ]] || exit 2
		command=("${@:2}")
		;;
	*)
		echo "usage: replay.sh record | replay.sh check [--pixy] -- <command...>" >&2
		exit 2
		;;
esac

shopt -s nullglob
cases=("$root"/tools/pixy/rpc-cases/*.json)
if [[ ${#cases[@]} -eq 0 ]]; then
	echo "no RPC cases found" >&2
	exit 1
fi

temp="$(mktemp -d "${TMPDIR:-/tmp}/pixy-rpc-replay.XXXXXX")"
trap 'rm -rf "$temp"' EXIT
passed=0
for scenario in "${cases[@]}"; do
	name="$(node -e '
		const { name } = JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8"));
		if (typeof name !== "string" || !/^[A-Za-z0-9._-]+$/.test(name) || [".", ".."].includes(name)) {
			throw new Error("invalid RPC case name");
		}
		process.stdout.write(name);
	' "$scenario")"
	actual="$temp/$name.jsonl"
	if [[ -e "$actual" ]]; then
		echo "duplicate RPC case $name" >&2
		exit 1
	fi
	if [[ "$mode" == record ]]; then
		second="$temp/$name.second"
		"${driver[@]}" --scenario "$scenario" --out "$actual" -- "${command[@]}"
		"${driver[@]}" --scenario "$scenario" --out "$second" -- "${command[@]}"
		if ! cmp -s "$actual" "$second"; then
			echo "$name produced different recordings" >&2
			diff -u -L "$name (first)" -L "$name (second)" "$actual" "$second" || true
			exit 1
		fi
	else
		expected="$recordings/$name.jsonl"
		succeeded=true
		if ! "${driver[@]}" --scenario "$scenario" --out "$actual" -- "${command[@]}"; then
			succeeded=false
			echo "$name failed to run" >&2
		fi
		if [[ ! -f "$expected" ]]; then
			echo "$name has no saved recording" >&2
			continue
		fi
		if ! cmp -s "$expected" "$actual"; then
			if [[ -f "$actual" ]]; then
				diff -u -L "$name (recorded)" -L "$name (build)" "$expected" "$actual" || true
			fi
			continue
		fi
		[[ "$succeeded" == true ]] || continue
	fi
	passed=$((passed + 1))
done

if [[ "$mode" == record ]]; then
	mkdir -p "$recordings"
	cp "$temp"/*.jsonl "$recordings/"
fi
echo "$passed/${#cases[@]} RPC cases passed"
[[ $passed -eq ${#cases[@]} ]]
