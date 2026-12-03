#!/usr/bin/env bash
# 공개 스냅샷에는 Pi 원본이 없다(ADR-055). 이 스크립트가 pin의 커밋을 받아 paths.txt의 경로를 저장소 뿌리에 두고 overlay.patch를 적용한다.
#   fetch.sh           원본을 받아 둔다. 이미 같은 pin·목록·패치로 받아 뒀으면 아무것도 안 한다
#   fetch.sh check     받은 결과와 지금 저장소의 해당 경로가 바이트 단위로 같은지만 본다. 다르면 실패한다
#   fetch.sh overlay   지금 저장소의 해당 경로와 원본의 차이로 overlay.patch를 다시 만든다(로컬에서 원본을 고쳤을 때)
# PIXY_UPSTREAM_URL로 pin의 주소를 바꿀 수 있다(로컬 클론으로 시험할 때). 저장소 뿌리에서 실행한다.
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd -P)"
here="$root/tools/pixy/upstream"
mode="${1:-fetch}"
url="${PIXY_UPSTREAM_URL:-$(sed -n 1p "$here/pin")}"
commit="$(sed -n 2p "$here/pin")"
paths=()
while IFS= read -r line || [ -n "$line" ]; do
	line="${line%$'\r'}"
	[ -n "$line" ] && paths+=("$line")
done < "$here/paths.txt"

work="$(mktemp -d "${TMPDIR:-/tmp}/pixy-upstream.XXXXXX")"
trap 'rm -rf "$work"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1

state="$(cat "$here/pin" "$here/paths.txt" "$here/overlay.patch" | git hash-object --stdin)"
stamp="$(git -C "$root" rev-parse --git-dir 2>/dev/null || true)"
[ -n "$stamp" ] && stamp="$(cd "$root" && cd "$stamp" && pwd -P)/pixy-upstream-stamp"

stage() {
	local dest="$1" existing=() p
	git init -q "$work/src"
	git -C "$work/src" fetch -q --depth 1 "$url" "$commit"
	for p in "${paths[@]}"; do
		[ -n "$(git -C "$work/src" ls-tree --name-only FETCH_HEAD -- "$p")" ] && existing+=("$p")
	done
	mkdir -p "$dest"
	git -C "$work/src" archive FETCH_HEAD -- "${existing[@]}" | tar -x -C "$dest"
}

apply_overlay() {
	[ -s "$here/overlay.patch" ] || return 0
	(cd "$1" && git apply --whitespace=nowarn "$here/overlay.patch")
}

case "$mode" in
fetch)
	if [ -n "$stamp" ] && [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$state" ] && [ -f "$root/packages/coding-agent/package.json" ]; then
		echo "Pi 원본이 이미 받아져 있음(${commit:0:12})"
		exit 0
	fi
	if git -C "$root" rev-parse --git-dir >/dev/null 2>&1; then
		dirty="$(git -C "$root" status --porcelain -- "${paths[@]}")" || { echo "대상 경로의 변경 여부를 확인하지 못해 덮어쓰지 않음" >&2; exit 1; }
		if [ -n "$stamp" ] && [ -f "$stamp" ]; then
			dirty="$(grep -v '^??' <<< "$dirty" || true)"
		fi
		if [ -n "$dirty" ]; then
			echo "대상 경로에 커밋하지 않은 변경이 있어 덮어쓰지 않음:" >&2
			head -20 <<< "$dirty" >&2
			exit 1
		fi
	fi
	stage "$work/out"
	apply_overlay "$work/out"
	cp -R "$work/out/." "$root/"
	[ -n "$stamp" ] && printf '%s\n' "$state" > "$stamp"
	echo "Pi 원본 ${commit:0:12}을 받아 overlay.patch를 적용함"
	;;
check)
	stage "$work/out"
	apply_overlay "$work/out"
	(cd "$work/out" && find . -type f | sed 's|^\./||' | LC_ALL=C sort) > "$work/want.txt"
	if git -C "$root" rev-parse --git-dir >/dev/null 2>&1; then
		(cd "$root" && git ls-files -z --cached --others --exclude-standard -- "${paths[@]}" | tr '\0' '\n' | LC_ALL=C sort -u) > "$work/have.txt"
	else
		(cd "$root" && find "${paths[@]}" \( -name node_modules -o -name dist \) -prune -o -type f -print | LC_ALL=C sort -u) > "$work/have.txt"
	fi
	status=0
	if ! diff -u "$work/want.txt" "$work/have.txt" > "$work/list.diff"; then
		echo "파일 목록이 다름(- 원본+패치에만, + 저장소에만):"
		grep '^[-+][^-+]' "$work/list.diff" | head -40
		status=1
	fi
	while IFS= read -r f; do
		[ -f "$root/$f" ] || continue
		cmp -s "$work/out/$f" "$root/$f" || { echo "내용이 다름: $f"; status=1; }
	done < "$work/want.txt"
	[ "$status" -eq 0 ] && echo "원본+패치와 저장소가 같음(${commit:0:12})"
	exit "$status"
	;;
overlay)
	stage "$work/base"
	git init -q "$work/diff"
	git -C "$work/diff" config core.autocrlf false
	cp -R "$work/base/." "$work/diff/"
	git -C "$work/diff" add -A
	git -C "$work/diff" -c user.name=x -c user.email=x@example.invalid commit -q -m base --allow-empty
	mkdir -p "$work/new"
	(cd "$root" && git ls-files -z --cached --others --exclude-standard -- "${paths[@]}") | (cd "$root" && xargs -0 -I{} sh -c 'mkdir -p "$1/$(dirname "$2")" && cp "$2" "$1/$2"' _ "$work/new" {})
	GIT_DIR="$work/diff/.git" GIT_WORK_TREE="$work/new" git add -A
	GIT_DIR="$work/diff/.git" GIT_WORK_TREE="$work/new" git diff --cached --binary --no-color --no-renames > "$here/overlay.patch"
	echo "overlay.patch 갱신: $(wc -l < "$here/overlay.patch") 줄"
	;;
*)
	echo "사용법: fetch.sh [check|overlay]" >&2
	exit 2
	;;
esac
