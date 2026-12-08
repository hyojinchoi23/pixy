#!/usr/bin/env bash
# 묶음 검사. 사용법: tools/pixy/gate.sh [기준 커밋, 기본 HEAD] [crate 이름...]
# crate를 주지 않으면 기준 커밋 이후(작업 트리 포함) 바뀐 crates/(workspace)와 rust/ crate를 고른다. workspace crate는 crate 이름(pixy-ai)이나 crates/ 폴더 이름(ai)으로 준다.
# 마지막 줄에 check=0(통과) 또는 check=1(실패)을 쓴다. 자세한 기록은 $PIXY_GATE_LOG(기본 /tmp/pixy-gate-<시각>).
set -uo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd -P)"
cd "$root"
export PATH="$HOME/.nvm/versions/node/v24.22.0/bin:$PATH"
required_node="$(<.nvmrc)"
required_node="${required_node#v}"
required_node="${required_node%%.*}"
if ! node_major="$(node -p 'process.versions.node.split(".")[0]')" || [[ ! "$node_major" =~ ^[0-9]+$ ]] || [ "$node_major" -lt "$required_node" ]; then
	echo "Node.js $required_node 이상이 필요함 (현재 ${node_major:-없음})"
	echo "check=1"
	exit 1
fi
export CARGO_NET_OFFLINE=true
command -v sccache >/dev/null && export RUSTC_WRAPPER="${RUSTC_WRAPPER:-sccache}"
base="${1:-HEAD}"
shift || true
logdir="${PIXY_GATE_LOG:-/tmp/pixy-gate-$(date +%Y%m%d-%H%M%S)}"
mkdir -p "$logdir"

ws_table="$(cargo metadata --format-version 1 --no-deps --offline | node -e '
const meta = JSON.parse(require("fs").readFileSync(0, "utf8"));
const path = require("path");
for (const p of meta.packages) console.log(`${path.relative(meta.workspace_root, path.dirname(p.manifest_path)).split(path.sep).join("/")} ${p.name}`);
')"
[ -n "$ws_table" ] || { echo "작업 공간 crate 목록을 읽지 못함"; echo "check=1"; exit 1; }
ws_crate_of_dir() { echo "$ws_table" | awk -v d="$1" '$1 == d {print $2}'; }
ws_dir_of_arg() { echo "$ws_table" | awk -v a="$1" '$2 == a || $1 == "crates/" a {print $1}'; }

if [ "$#" -gt 0 ]; then
	crates=("$@")
else
	crates=()
	changed_files="$({ git diff --name-only "$base" -- rust/ crates/ Cargo.toml Cargo.lock clippy.toml; git ls-files -o --exclude-standard rust/ crates/; } | sort -u)"
	while IFS= read -r c; do [ -n "$c" ] && crates+=("$c"); done < <(
		{
			echo "$changed_files" | awk -F/ '$1 == "rust" && NF > 2 {print $2}' |
				while read -r c; do [ -f "rust/$c/Cargo.toml" ] && echo "$c"; done
			echo "$changed_files" | awk -F/ '$1 == "crates" && NF > 2 {print "crates/" $2}' |
				while read -r d; do ws_crate_of_dir "$d"; done
			if echo "$changed_files" | grep -qE '^(Cargo\.toml|Cargo\.lock|clippy\.toml)$'; then echo "$ws_table" | awk '{print $2}'; fi
		} | sort -u
	)
	grown=0
	[ "${#crates[@]}" -gt 0 ] && grown=1
	while [ "$grown" = 1 ]; do
		grown=0
		for toml in crates/*/Cargo.toml rust/*/Cargo.toml; do
			dep_dir="$(basename "$(dirname "$toml")")"
			case "$toml" in
				crates/*) dep="$(ws_crate_of_dir "crates/$dep_dir")" ;;
				*) dep="$dep_dir" ;;
			esac
			[ -n "$dep" ] || continue
			[[ " ${crates[*]} " == *" $dep "* ]] && continue
			for c in "${crates[@]}"; do
				cdir="$(ws_dir_of_arg "$c")"
				[ -n "$cdir" ] || continue
				if grep -qE "path *= *\"(\.\./)+(crates/)?${cdir#crates/}\"" "$toml"; then crates+=("$dep"); grown=1; break; fi
			done
		done
	done
fi

normalized=()
for c in ${crates[@]+"${crates[@]}"}; do
	d="$(ws_dir_of_arg "$c")"
	normalized+=("$([ -n "$d" ] && ws_crate_of_dir "$d" || echo "$c")")
done
crates=(${normalized[@]+"${normalized[@]}"})

fail=0
report() { echo "$1"; echo "$1" >> "$logdir/summary"; }

for crate in ${crates[@]+"${crates[@]}"}; do
	log="$logdir/$crate.log"
	ws_dir="$(ws_dir_of_arg "$crate")"
	if [ -n "$ws_dir" ]; then
		pkg="$(ws_crate_of_dir "$ws_dir")"
		(
			cargo fmt -p "$pkg" --check &&
				cargo clippy -p "$pkg" --all-targets -- -D warnings &&
				cargo test -p "$pkg" --no-fail-fast
		) > "$log" 2>&1
		status=$?
		counts="$(grep -E '^test result' "$log" | awk '{p += $4; f += $6} END {printf "통과 %d 실패 %d", p, f}')"
		broken="$(grep -cE 'process didn.t exit successfully|panicked at|^error(\[|:)' "$log")"
		[ "$status" = 0 ] || fail=1
		report "$pkg: fmt·clippy·test exit=$status, $counts, 오류 표지 $broken"
		continue
	fi
	if grep -q '"rust-anything/front-door@' "rust/$crate/rust-anything.json" 2>/dev/null; then
		bin="$root/rust/$crate/target/debug/pixy"
		case "$OSTYPE" in
			msys*|cygwin*|win32*) bin="$bin.exe" ;;
		esac
		package_dir="$(cd "$logdir" && pwd -P)/package"
		(
			cd "rust/$crate" && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo build
		) > "$log" 2>&1 &&
			PIXY_APP_REPORT_DIR="$logdir" node tools/pixy/app-replay/run.mjs "$bin" >> "$log" 2>&1
		status=$?
		packaged=0
		if bash tools/pixy/package.sh "$bin" "$package_dir" >> "$log" 2>&1; then
			(cd / && env -u PI_PACKAGE_DIR -u PIXY_PACKAGE_DIR -u RUST_ANYTHING_REPO "$package_dir/${bin##*/}" --version && env -u PI_PACKAGE_DIR -u PIXY_PACKAGE_DIR -u RUST_ANYTHING_REPO "$package_dir/${bin##*/}" --help) >> "$log" 2>&1 || packaged=1
		else
			packaged=1
		fi
		[ "$packaged" = 0 ] || fail=1
		report "$crate: 자산 폴더 실행(저장소 밖 --version·--help) exit=$packaged"
		[ "$status" = 0 ] || fail=1
		cases="$(grep -E '[0-9]+/[0-9]+ cases passed' "$log" | tail -1)"
		[[ "$cases" =~ ([0-9]+)/([0-9]+)\ cases\ passed ]] && [ "${BASH_REMATCH[1]}" = "${BASH_REMATCH[2]}" ] || fail=1
		fallback="$(grep -E '^Fallback rate' "$log" | tail -1)"
		report "$crate: 원본 drift·Pixy replay exit=$status${cases:+, $cases}${fallback:+, $fallback}"
		continue
	fi
	if [ -f "rust/$crate/rust-anything.json" ]; then
		bash tools/pixy/unit/check.sh "$crate" > "$log" 2>&1
		line="$(grep -E '^check=' "$log" | tail -1)"
		[ "$line" = "check=0" ] || fail=1
		report "$crate: unit check.sh ${line:-check=?}"
		continue
	fi
	report "$crate: 알 수 없는 crate"
	fail=1
done

changed=" ${crates[*]-} "
if [[ "$changed" == *" pixy-ai "* ]]; then
	node tools/pixy/diff/ai-stream/compare.mjs > "$logdir/ai-stream.log" 2>&1 || fail=1
	report "ai-stream: $(tail -1 "$logdir/ai-stream.log")"
fi
if [[ "$changed" == *" pixy-ai "* || "$changed" == *" pixy-agent "* ]]; then
	node tools/pixy/diff/agent-loop/compare.mjs > "$logdir/agent-loop.log" 2>&1 || fail=1
	report "agent-loop: $(tail -1 "$logdir/agent-loop.log")"
fi
if [[ "$changed" == *" pixy-ai "* || "$changed" == *" pixy-core "* ]] && [ -f tools/pixy/diff/system-prompt/compare.mjs ]; then
	node tools/pixy/diff/system-prompt/compare.mjs > "$logdir/system-prompt.log" 2>&1 || fail=1
	report "system-prompt: $(tail -1 "$logdir/system-prompt.log")"
fi
map_args=()
for c in ${crates[@]+"${crates[@]}"}; do
	[ -n "$(ws_dir_of_arg "$c")" ] && map_args+=(--crate "$c")
done
[ "${#map_args[@]}" -gt 0 ] && map_args=(--cargo "${map_args[@]}")
node tools/pixy/checks/test-map.mjs ${map_args[@]+"${map_args[@]}"} > "$logdir/test-map.log" 2>&1 || fail=1
report "test-map: $(tail -1 "$logdir/test-map.log")"
node tools/pixy/checks/codebase.mjs > "$logdir/codebase.log" 2>&1 || fail=1
report "codebase: $(tail -1 "$logdir/codebase.log")"
bash tools/pixy/secret-scan.sh HEAD > "$logdir/secret-scan.log" 2>&1 || fail=1
report "유출 검사(HEAD): $(tail -1 "$logdir/secret-scan.log")"
head_tree="$(git rev-parse 'HEAD^{tree}')"
if index_tree="$(git write-tree 2>/dev/null)"; then
	if [ "$index_tree" = "$head_tree" ]; then
		report "유출 검사(인덱스): HEAD와 같음"
	else
		bash tools/pixy/secret-scan.sh "$index_tree" > "$logdir/secret-scan-index.log" 2>&1 || fail=1
		report "유출 검사(인덱스 ${index_tree:0:10}, 커밋될 스테이징 내용): $(tail -1 "$logdir/secret-scan-index.log")"
	fi
else
	index_tree=""
	fail=1
	report "유출 검사(인덱스): 인덱스 트리를 만들지 못함(병합 충돌 등)"
fi
snapshot_index="$(mktemp -t pixy-gate-index.XXXXXX)" || snapshot_index=""
if [ -n "$snapshot_index" ] && cp "$(git rev-parse --git-path index)" "$snapshot_index" 2>/dev/null &&
	GIT_INDEX_FILE="$snapshot_index" git add -A -- . 2>/dev/null &&
	snapshot_tree="$(GIT_INDEX_FILE="$snapshot_index" git write-tree 2>/dev/null)"; then
	if [ "$snapshot_tree" = "$head_tree" ] || [ "$snapshot_tree" = "$index_tree" ]; then
		report "유출 검사(작업 트리 스냅샷): 이미 검사한 트리와 같음"
	else
		bash tools/pixy/secret-scan.sh "$snapshot_tree" > "$logdir/secret-scan-worktree.log" 2>&1 || fail=1
		report "유출 검사(작업 트리 스냅샷 ${snapshot_tree:0:10}, 수정·새 파일 포함): $(tail -1 "$logdir/secret-scan-worktree.log")"
	fi
else
	fail=1
	report "유출 검사(작업 트리 스냅샷): 스냅샷을 만들지 못함"
fi
[ -z "$snapshot_index" ] || rm -f "$snapshot_index"
bash .claude/hooks/guard-push.test.sh > "$logdir/guard-push-test.log" 2>&1 || fail=1
report "보호 시험(guard-push): $(grep -c '^OK' "$logdir/guard-push-test.log")개 통과, $(grep -c '^틀림' "$logdir/guard-push-test.log")개 실패"
bash tools/pixy/checks/public-guard.test.sh > "$logdir/public-guard-test.log" 2>&1 || fail=1
report "보호 시험(public-guard): $(grep -c '^OK' "$logdir/public-guard-test.log")개 통과, $(grep -c '^틀림' "$logdir/public-guard-test.log")개 실패"
llvm_bin=/opt/homebrew/opt/llvm/bin
if [ "${#crates[@]}" -gt 0 ]; then
	if cargo xwin --version >/dev/null 2>&1 && PATH="$llvm_bin:$PATH" command -v clang-cl >/dev/null; then
		PATH="$llvm_bin:$PATH" cargo xwin clippy --target x86_64-pc-windows-msvc --target-dir target/xwin --workspace --all-targets -- -D warnings > "$logdir/windows-clippy.log" 2>&1
		status=$?
		[ "$status" = 0 ] || fail=1
		report "windows-clippy: exit=$status"
	else
		report "windows-clippy: 건너뜀: 도구 없음(cargo-xwin, clang-cl)"
	fi
else
	report "windows-clippy: 건너뜀: 바뀐 crate 없음"
fi
dirty="$(git status --porcelain packages | wc -l | tr -d ' ')"
[ "$dirty" = 0 ] || fail=1
report "packages 원본 변경: ${dirty}개"
report "기록: $logdir"
echo "check=$fail" | tee -a "$logdir/summary"
exit "$fail"
