#!/usr/bin/env bash
# 공개 전 유출 검사. 사용법: secret-scan.sh <트리 또는 커밋>
#   1) 이 컴퓨터 사용자의 실제 신원(홈 경로, 계정 이름, git 이메일): 어디서든 예외 없이 막는다. 값은 실행할 때만 읽는다.
#   2) 금지 파일 이름: 내용이 비어 있거나 인증 값이 없을 때만 통과.
#   3) 개인정보·토큰 모양 문자열(packages/는 원본 Pi 공개 코드라 제외), 알려진 가짜 값은 값 모양으로 통과.
#   4) gitleaks(tools/pixy/gitleaks.toml). 없으면 실패.
# 예외 파일은 tools/pixy/publish-allow.txt(경로 패턴)에 이유와 함께 적는다. 1)에는 예외가 없다.
set -uo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd -P)"
cd "$root"
commit_meta=0
if [ "${1:-}" = --commit-meta ]; then commit_meta=1; shift; fi
target="${1:?트리 또는 커밋을 주세요}"
fail=0
work="$(mktemp -d -t pixy-secret-scan.XXXXXX)" || { echo "임시 폴더를 만들 수 없어 검사를 끝낼 수 없음" >&2; exit 1; }
trap 'rm -rf "$work" "$work.report.json"' EXIT
git rev-parse --verify --quiet "$target^{tree}" >/dev/null || { echo "검사 대상을 읽을 수 없음: 트리나 커밋이 아님" >&2; exit 1; }

run_grep() {
	local out="$1" rc
	shift
	git grep "$@" > "$out" 2>/dev/null
	rc=$?
	if [ "$rc" -gt 1 ]; then
		echo "검사 오류: git grep 실패(종료 코드 $rc)"
		fail=1
		: > "$out"
	fi
}

allowed=()
if [ -f tools/pixy/publish-allow.txt ]; then
	while IFS= read -r line || [ -n "$line" ]; do
		case "$line" in ''|'#'*) ;; *) allowed+=("$line") ;; esac
	done < tools/pixy/publish-allow.txt
fi
is_allowed() {
	local file="$1" pattern
	for pattern in ${allowed[@]+"${allowed[@]}"}; do
		[[ "$file" == $pattern ]] && return 0
	done
	return 1
}

identity=()
[ -n "${HOME:-}" ] && [ "$HOME" != / ] && identity+=("$HOME")
[ -n "${USER:-}" ] && [ "${#USER}" -ge 4 ] && identity+=("$USER")
email="$(git config user.email || true)"
if [ -n "$email" ]; then
	identity+=("$email")
	local_part="${email%@*}"
	[ "${#local_part}" -ge 4 ] && identity+=("$local_part")
fi
name="$(git config user.name || true)"
[ "${#name}" -ge 4 ] && identity+=("$name")
if [ -n "${HOME:-}" ] && [ -f "$HOME/.pixy/identity-terms.txt" ]; then
	while IFS= read -r line || [ -n "$line" ]; do
		case "$line" in ''|'#'*) ;; *) [ "${#line}" -ge 4 ] && identity+=("$line") ;; esac
	done < "$HOME/.pixy/identity-terms.txt"
fi
public=()
if [ -f tools/pixy/public-identity.txt ]; then
	while IFS= read -r line || [ -n "$line" ]; do [ -n "$line" ] && public+=("$line"); done < tools/pixy/public-identity.txt
fi
strip_public() {
	local text="$1" value
	for value in ${public[@]+"${public[@]}"}; do text="${text//"$value"/}"; done
	printf '%s' "$text"
}
git ls-tree -r -z --name-only "$target" | tr '\0' '\n' > "$work/paths.txt"
[ "${PIPESTATUS[0]}" = 0 ] || { echo "검사 오류: 파일 목록을 읽을 수 없음"; fail=1; }
if [ "$commit_meta" = 1 ] && [ "$(git cat-file -t "$target" 2>/dev/null)" = commit ]; then
	git log -1 --format='%an%n%ae%n%cn%n%ce%n%B' "$target" > "$work/meta.txt" || { echo "검사 오류: 커밋 메타데이터를 읽을 수 없음"; fail=1; }
else
	: > "$work/meta.txt"
fi
meta_text="$(strip_public "$(cat "$work/meta.txt")")"
for term in ${identity[@]+"${identity[@]}"}; do
	found=""
	run_grep "$work/text.txt" -I -n -i -F -e "$term" "$target" -- .
	while IFS= read -r hit; do
		[ -n "$hit" ] || continue
		rest="$(strip_public "${hit#*:*:*:}")"
		grep -qiF -e "$term" <<< "$rest" && found="$found$(cut -d: -f2-3 <<< "$hit")"$'\n'
	done < "$work/text.txt"
	run_grep "$work/bin-all.txt" -a -l -i -F -e "$term" "$target" -- .
	run_grep "$work/bin-text.txt" -I -l -i -F -e "$term" "$target" -- .
	while IFS= read -r hit; do
		[ -n "$hit" ] || continue
		grep -qxF -e "$hit" "$work/bin-text.txt" || found="${found}${hit#*:} (이진 파일)"$'\n'
	done < "$work/bin-all.txt"
	while IFS= read -r path; do
		[ -n "$path" ] || continue
		rest="$(strip_public "$path")"
		grep -qiF -e "$term" <<< "$rest" && found="${found}${path} (파일 이름)"$'\n'
	done < <(grep -iF -e "$term" "$work/paths.txt")
	if grep -qiF -e "$term" <<< "$meta_text"; then
		found="${found}커밋 작성자·커미터 이름·이메일·메시지"$'\n'
	fi
	if [ -n "$found" ]; then
		echo "실제 신원 정보가 들어 있음(예외 없음):"
		echo "$found" | sed 's/^/  /'
		fail=1
	fi
done

while IFS= read -r file; do
	[ -n "$file" ] || continue
	content="$(git show "$target:$file" 2>/dev/null)" || { echo "검사 오류: 파일을 읽을 수 없음: $file"; fail=1; continue; }
	case "$file" in
	*auth.json|*credentials.json)
		node -e 'const v = JSON.parse(process.argv[1] || "{}"); process.exit(v && typeof v === "object" && Object.keys(v).length === 0 ? 0 : 1)' "$content" 2>/dev/null && continue ;;
	*.npmrc|*.netrc)
		grep -qiE '_auth|token|password|login' <<< "$content" || continue ;;
	esac
	is_allowed "$file" && continue
	echo "금지 파일: $file"
	fail=1
done < <(grep -E '(^|/)(\.env(\..+)?|auth\.json|credentials\.json|\.npmrc|\.netrc|id_(rsa|ed25519|ecdsa)[^/]*|[^/]+\.(pem|key|p12|pfx|keystore))$' "$work/paths.txt" | grep -vE '(^|/)\.env\.example$')

placeholder='user|users|me|me2|you|example|foo|bar|baz|test|tester|victim|reporter|runner|alice|bob|admin|name|username|someone|fedora|ubuntu|pi|dev'
pattern='/Users/[A-Za-z][A-Za-z0-9._-]*|/home/[a-z][a-z0-9_-]*/|C:\\\\Users\\\\[A-Za-z][A-Za-z0-9._-]*|[A-Za-z0-9._%+-]+@(gmail|naver|daum|hanmail|kakao|outlook|hotmail|icloud|yahoo)\.(com|net)|-----BEGIN [A-Z ]*PRIVATE KEY|ghp_[A-Za-z0-9]{20}|gho_[A-Za-z0-9]{20}|github_pat_[A-Za-z0-9_]{20}|sk-(proj-|ant-)?[A-Za-z0-9_-]{24}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{30}|xox[abpr]-[A-Za-z0-9-]{10}|eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}|"(access|refresh|access_token|refresh_token|id_token|api_key|apiKey)"[[:space:]]*:[[:space:]]*"[^"<$]{24,}"'
placeholder="$placeholder|$(tr '|' '\n' <<< "$placeholder" | awk '{print toupper(substr($0,1,1)) substr($0,2)}' | paste -sd '|' -)"
fake='/(Users|home)/('"$placeholder"')([/"'"'"' ]|$)|\\\\Users\\\\('"$placeholder"')(\\\\|["'"'"'/ ]|$)|AIzaSyExample[A-Za-z0-9_-]*|eyJhbGciOiJub25lIn0[A-Za-z0-9_.-]*'
run_grep "$work/suspect.txt" -I -n -E "$pattern" "$target" -- . ':!packages'
while IFS= read -r hit; do
	[ -n "$hit" ] || continue
	file="${hit#*:}"; file="${file%%:*}"
	is_allowed "$file" && continue
	text="${hit#*:*:*:}"
	rest="$(sed -E "s#$fake##g" <<< "$text")"
	grep -qE "$pattern" <<< "$rest" || continue
	line="${hit#*:*:}"; line="${line%%:*}"
	echo "의심 문자열(일반 모양 검사): $file:$line"
	fail=1
done < "$work/suspect.txt"

if command -v gitleaks >/dev/null; then
	tmp="$work/tree"
	mkdir "$tmp"
	report="$work.report.json"
	if ! git archive "$target" | tar -x -C "$tmp"; then
		echo "gitleaks 검사를 끝내지 못함: 아카이브 추출 실패"
		fail=1
	elif ! gitleaks dir "$tmp" --no-banner --redact --config tools/pixy/gitleaks.toml --exit-code 0 --report-format json --report-path "$report" >/dev/null 2>&1; then
		echo "gitleaks 검사를 끝내지 못함: 실행 실패"
		fail=1
	elif [ ! -f "$report" ]; then
		echo "gitleaks 검사를 끝내지 못함: 보고서가 없음"
		fail=1
	elif ! node -e 'for (const f of JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"))) console.log([f.File, f.RuleID, f.StartLine].join("\t"))' "$report" > "$work/leaks.tsv" 2>/dev/null; then
		echo "gitleaks 검사를 끝내지 못함: 보고서를 읽을 수 없음"
		fail=1
	else
		while IFS=$'\t' read -r file rule line; do
			[ -n "$file" ] || continue
			rel="${file#"$tmp"/}"
			is_allowed "$rel" && continue
			echo "gitleaks($rule): $rel:$line"
			fail=1
		done < "$work/leaks.tsv"
	fi
else
	echo "gitleaks가 없어 검사를 끝까지 할 수 없음(brew install gitleaks)"
	fail=1
fi

[ "$fail" = 0 ] && echo "유출 검사 통과: $target"
exit "$fail"
