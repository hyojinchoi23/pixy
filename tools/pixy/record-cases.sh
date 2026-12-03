#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$root"

cases="$(mktemp)"
trap 'rm -f "$cases"' EXIT
{ node tools/pixy/cases/print-modes.mjs; node tools/pixy/cases/entry-edges.mjs; } >"$cases"

tools/pixy/with-mock.sh rust-anything app record . \
	--no-traps \
	--normalize timestamps \
	--normalize uuids \
	--normalize 'pkg-root=([A-Za-z]:)?([/\\]+[^/\\":<>\r\n]+)*[/\\]+packages[/\\]+coding-agent' \
	--normalize 'epoch-ms=p":[0-9]{10,}' \
	--normalize 'duration-ms=nMs":[0-9]+' \
	--normalize 'wall-time=ds":[0-9.]+' \
	--inputs "$cases" \
	--timeout 60 \
	--name pixy \
	-- node packages/coding-agent/dist/bundle/cli.js
