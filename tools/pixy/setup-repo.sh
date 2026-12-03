#!/usr/bin/env bash
# 이 저장소를 받은 뒤 한 번, 그리고 tools/pixy/git-hooks의 훅을 고친 뒤마다 실행한다. 공개 원격 보호(ADR-041, ADR-049)용 git 설정을 켠다.
# core.hooksPath를 이 저장소의 .git/hooks 절대 경로로 고정한다. 전역·시스템 설정의 hooksPath보다 저장소 설정이 이기므로, Git이 항상 설치한 훅을 쓴다.
set -euo pipefail
cd "$(dirname "$0")/../.."
common="$(cd "$(git rev-parse --git-common-dir)" && pwd -P)"
hooks="$common/hooks"
mkdir -p "$hooks"
for hook in tools/pixy/git-hooks/*; do
	install -m 0755 "$hook" "$hooks/$(basename "$hook")"
done
git config core.hooksPath "$hooks"
git config remote.origin.push refs/heads/public:refs/heads/main 2>/dev/null || true
chosen="$(cd "$(git rev-parse --git-path hooks)" && pwd -P)"
[ "$chosen" = "$hooks" ] || { echo "설치 실패: Git이 고르는 훅 경로($chosen)가 설치 경로($hooks)와 다르다." >&2; exit 1; }
for hook in tools/pixy/git-hooks/*; do
	[ -x "$hooks/$(basename "$hook")" ] || { echo "설치 실패: $hooks/$(basename "$hook")에 실행 권한이 없다." >&2; exit 1; }
done
command -v gitleaks >/dev/null || echo "gitleaks가 없다. 공개 전 유출 검사에 필요하다(brew install gitleaks)."
echo "훅 설치: $hooks"
git config --get-regexp 'core.hookspath|remote.origin.push' || true
