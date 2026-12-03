#!/usr/bin/env bash
# 공개 원격용 스냅샷. 로컬 이력은 그대로 두고, HEAD 트리에서 publish-exclude.txt의 경로를 뺀 커밋을 public 브랜치에 쌓는다.
#   publish.sh          스냅샷 커밋만 만든다(push 없음)
#   publish.sh push     스냅샷을 만든 뒤 public을 origin main으로 push한다
#   publish.sh push --replace-remote <원격 main 커밋>
#                       원격 main이 그 커밋일 때만 public으로 덮어쓴다(--force-with-lease). 사용자가 원격 이력 교체를 정했을 때만 쓴다
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd -P)"
cd "$root"
excludes=()
while IFS= read -r line; do [ -n "$line" ] && excludes+=("$line"); done < tools/pixy/publish-exclude.txt
upstream_count=0
[ -r tools/pixy/upstream/paths.txt ] || { echo "tools/pixy/upstream/paths.txt를 읽을 수 없어 스냅샷을 만들지 않음" >&2; exit 1; }
while IFS= read -r line || [ -n "$line" ]; do
	line="${line%$'\r'}"
	[ -n "$line" ] && { excludes+=("$line"); upstream_count=$((upstream_count + 1)); }
done < tools/pixy/upstream/paths.txt
[ "$upstream_count" -gt 0 ] || { echo "tools/pixy/upstream/paths.txt가 비어 있어 스냅샷을 만들지 않음" >&2; exit 1; }

lock="$(git rev-parse --git-common-dir)/pixy-publish.lock"
waited=0
until mkdir "$lock" 2>/dev/null; do
	owner="$(cat "$lock/pid" 2>/dev/null || true)"
	if [ -n "$owner" ] && ! kill -0 "$owner" 2>/dev/null; then
		if mkdir "$lock.reclaim" 2>/dev/null; then
			[ "$(cat "$lock/pid" 2>/dev/null || true)" = "$owner" ] && rm -rf "$lock"
			rmdir "$lock.reclaim"
		elif [ -n "$(find "$lock.reclaim" -maxdepth 0 -mmin +1 2>/dev/null)" ]; then
			rmdir "$lock.reclaim" 2>/dev/null || true
		fi
		continue
	fi
	if [ "$waited" -ge 300 ]; then
		echo "다른 publish.sh가 끝나지 않아 기다리다 멈춤(잠금 $lock)" >&2
		exit 1
	fi
	sleep 1
	waited=$((waited + 1))
done
echo $$ > "$lock/pid"
head_full="$(git rev-parse HEAD)"
index="$(mktemp -t pixy-publish-index.XXXXXX)"
trap 'rm -f "$index"; rm -rf "$lock"' EXIT
GIT_INDEX_FILE="$index" git read-tree "$head_full"
GIT_INDEX_FILE="$index" git rm -r --cached --quiet --ignore-unmatch -- "${excludes[@]}"
tree="$(GIT_INDEX_FILE="$index" git write-tree)"

bash tools/pixy/secret-scan.sh "$tree" || { echo "유출 검사 실패로 스냅샷을 만들지 않음" >&2; exit 1; }

export GIT_AUTHOR_NAME="hyojinchoi23" GIT_COMMITTER_NAME="hyojinchoi23"
export GIT_AUTHOR_EMAIL="199247145+hyojinchoi23@users.noreply.github.com" GIT_COMMITTER_EMAIL="199247145+hyojinchoi23@users.noreply.github.com"
head="${head_full:0:7}"
if git rev-parse -q --verify refs/heads/public >/dev/null; then
	if [ "$(git rev-parse 'refs/heads/public^{tree}')" = "$tree" ]; then
		published="$(git rev-parse refs/heads/public)"
		echo "바뀐 것 없음: public = ${published:0:7}"
	else
		previous="$(git rev-parse refs/heads/public)"
		commit="$(git commit-tree "$tree" -p "$previous" -m "Pixy snapshot from $head")"
		git update-ref refs/heads/public "$commit" "$previous"
		published="$commit"
		echo "public = $(git rev-parse --short refs/heads/public) (원본 $head)"
	fi
else
	commit="$(git commit-tree "$tree" -m "Pixy snapshot from $head")"
	git update-ref refs/heads/public "$commit" ""
	published="$commit"
	echo "public = $(git rev-parse --short refs/heads/public) (원본 $head, 첫 스냅샷)"
fi
if [ "${1:-}" = push ]; then
	[ "$(git rev-parse refs/heads/public)" = "$published" ] && [ "$(git rev-parse 'refs/heads/public^{tree}')" = "$tree" ] || { echo "public이 검사한 커밋과 달라 push하지 않음" >&2; exit 1; }
	if [ "${2:-}" = --replace-remote ]; then
		[ -n "${3:-}" ] || { echo "교체할 원격 main 커밋을 적어야 함" >&2; exit 1; }
		git push --force-with-lease="main:$3" origin public:main
	else
		git push origin public:main
	fi
fi
