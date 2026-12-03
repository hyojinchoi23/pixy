#!/usr/bin/env bash
# 공개 원격 보호 시험: secret-scan.sh, git-hooks/pre-push, publish.sh를 임시 저장소와 로컬 bare 원격으로 시험한다.
# 이 저장소와 원격 설정은 건드리지 않는다. 가짜 신원 값은 이 파일 안의 임시 값뿐이다. 사용법: bash tools/pixy/checks/public-guard.test.sh
export PATH="$HOME/.nvm/versions/node/v24.22.0/bin:$PATH"
src="$(cd "$(dirname "$0")/../../.." && pwd -P)"
command -v gitleaks >/dev/null || { echo "gitleaks가 없어 시험할 수 없음(brew install gitleaks)"; exit 1; }
tmp="$(mktemp -d -t pixy-public-guard.XXXXXX)" || exit 1
trap 'rm -rf "$tmp"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_NOSYSTEM=1
fake_home=/home/zq-tester
fake_name=zq-secret-person
fake_email="$fake_name@example.invalid"
public_email="$(sed -n 1p "$src/tools/pixy/public-identity.txt")"
public_name="$(sed -n 3p "$src/tools/pixy/public-identity.txt")"
zero=0000000000000000000000000000000000000000
status=0
check() {
	local name="$1" want="$2" got="$3"
	if [ "$want" = "$got" ]; then echo "OK $name"; else echo "틀림 $name (기대 $want, 결과 $got)"; status=1; fi
}
contains() {
	local name="$1" needle="$2" text="$3"
	if grep -qF -- "$needle" <<< "$text"; then echo "OK $name"; else echo "틀림 $name (출력에 '$needle' 없음)"; status=1; fi
}
absent() {
	local name="$1" needle="$2" text="$3"
	if grep -qF -- "$needle" <<< "$text"; then echo "틀림 $name (출력에 값이 다시 나옴)"; status=1; else echo "OK $name"; fi
}

new_repo() {
	local dir="$1" name="${2:-$fake_name}" email="${3:-$fake_email}"
	mkdir -p "$dir/tools/pixy/git-hooks"
	cp "$src/tools/pixy/secret-scan.sh" "$src/tools/pixy/publish.sh" "$src/tools/pixy/public-identity.txt" "$src/tools/pixy/publish-exclude.txt" "$src/tools/pixy/gitleaks.toml" "$src/tools/pixy/publish-allow.txt" "$dir/tools/pixy/"
	cp "$src/tools/pixy/git-hooks/pre-push" "$dir/tools/pixy/git-hooks/"
	git -C "$dir" init -q -b main
	git -C "$dir" config user.name "$name"
	git -C "$dir" config user.email "$email"
	echo clean > "$dir/readme.txt"
	git -C "$dir" add -A
	git -C "$dir" commit -q -m "base"
}
scan() {
	(cd "$1" && shift && env HOME="$fake_home" USER=zq-tester bash tools/pixy/secret-scan.sh "$@" 2>&1)
}
scan_with_path() {
	local dir="$1" path="$2"
	shift 2
	(cd "$dir" && PATH="$path:$PATH" env HOME="$fake_home" USER=zq-tester bash tools/pixy/secret-scan.sh "$@" 2>&1)
}
commit_file() {
	local dir="$1" path="$2" content="$3"
	mkdir -p "$dir/$(dirname "$path")"
	printf '%s' "$content" > "$dir/$path"
	git -C "$dir" add -A
	git -C "$dir" commit -q -m "add"
}

repo="$tmp/repo"
new_repo "$repo"
out="$(scan "$repo" HEAD)"; check "깨끗한 커밋은 통과" 0 "$?"
out="$(scan "$repo" 0123456789abcdef)"; check "없는 대상은 실패" 1 "$?"

shim="$tmp/shim"; mkdir -p "$shim"
printf '#!/bin/sh\nexit 2\n' > "$shim/gitleaks"; chmod +x "$shim/gitleaks"
out="$(scan_with_path "$repo" "$shim" HEAD)"; check "gitleaks 실행 실패는 실패" 1 "$?"
contains "gitleaks 실행 실패 메시지" "gitleaks 검사를 끝내지 못함" "$out"
printf '#!/bin/sh\nexit 0\n' > "$shim/gitleaks"
out="$(scan_with_path "$repo" "$shim" HEAD)"; check "gitleaks 보고서 없음은 실패" 1 "$?"
printf '#!/bin/sh\nwhile [ $# -gt 0 ]; do [ "$1" = --report-path ] && echo "not json" > "$2"; shift; done\nexit 0\n' > "$shim/gitleaks"
out="$(scan_with_path "$repo" "$shim" HEAD)"; check "gitleaks 보고서 파싱 실패는 실패" 1 "$?"
contains "파싱 실패 메시지" "보고서를 읽을 수 없음" "$out"

token="ghp_$(printf %s a1B2c3D4e5F6g7H8i9J0)"
commit_file "$repo" token.txt "key=$token"
out="$(scan "$repo" HEAD)"; check "토큰 모양 문자열은 실패" 1 "$?"
contains "토큰 위치 보고" "token.txt:1" "$out"
absent "토큰 값은 출력하지 않음" "$token" "$out"
git -C "$repo" rm -q token.txt && git -C "$repo" commit -q -m rm

commit_file "$repo" notes.txt "path $fake_home/work"
out="$(scan "$repo" HEAD)"; check "신원이 파일 내용에 있으면 실패" 1 "$?"
contains "신원 위치 보고" "notes.txt:1" "$out"
absent "신원 값은 출력하지 않음" "$fake_home/work" "$out"
git -C "$repo" rm -q notes.txt && git -C "$repo" commit -q -m rm

commit_file "$repo" "dir/zq-tester-file.txt" "x"
out="$(scan "$repo" HEAD)"; check "신원이 파일 이름에 있으면 실패" 1 "$?"
contains "파일 이름 보고" "(파일 이름)" "$out"
git -C "$repo" rm -q "dir/zq-tester-file.txt" && git -C "$repo" commit -q -m rm

printf 'AB\000%s\000CD' "zq-tester" > "$repo/blob.bin"
git -C "$repo" add -A && git -C "$repo" commit -q -m bin
out="$(scan "$repo" HEAD)"; check "신원이 이진 파일에 있으면 실패" 1 "$?"
contains "이진 파일 보고" "blob.bin (이진 파일)" "$out"
git -C "$repo" rm -q blob.bin && git -C "$repo" commit -q -m rm

commit_file "$repo" "한글/auth.json" '{"access_token":"abc"}'
out="$(scan "$repo" HEAD)"; check "비ASCII 경로 아래 금지 파일은 실패" 1 "$?"
contains "비ASCII 경로 금지 파일 보고" "금지 파일: 한글/auth.json" "$out"
git -C "$repo" rm -q -r 한글 && git -C "$repo" commit -q -m rm

named="$tmp/named"
new_repo "$named" "Zqdisplay Person" "zqmail@example.invalid"
out="$(scan "$named" HEAD)"; check "표시 이름이 달라도 깨끗한 커밋은 통과" 0 "$?"
commit_file "$named" notes.txt "written by Zqdisplay Person"
out="$(scan "$named" HEAD)"; check "표시 이름이 파일 내용에 있으면 실패" 1 "$?"
contains "표시 이름 위치 보고" "notes.txt:1" "$out"
absent "표시 이름 값은 출력하지 않음" "Zqdisplay" "$out"
git -C "$named" rm -q notes.txt && git -C "$named" commit -q -m rm
commit_file "$named" "zqdisplay person.txt" "x"
out="$(scan "$named" HEAD)"; check "표시 이름이 파일 이름에 있으면 실패" 1 "$?"
git -C "$named" rm -q "zqdisplay person.txt" && git -C "$named" commit -q -m rm

out="$(scan "$repo" HEAD)"; check "정리 뒤 다시 통과" 0 "$?"
out="$(scan "$repo" --commit-meta HEAD)"; check "작성자 이름이 신원이면 --commit-meta는 실패" 1 "$?"
contains "작성자 보고" "커밋 작성자·커미터" "$out"
absent "작성자 값은 출력하지 않음" "$fake_name" "$out"

public="$tmp/public-clone"
new_repo "$public" "$public_name" "$public_email"
echo more >> "$public/readme.txt"
git -C "$public" commit -q -am "public author"
out="$(scan "$public" --commit-meta HEAD)"; check "공개 신원 커밋은 --commit-meta 통과" 0 "$?"
pub="$(git -C "$public" rev-parse HEAD)"
git -C "$public" commit -q --allow-empty -m "contact zq-tester about this"
out="$(scan "$public" --commit-meta HEAD)"; check "메시지에 신원이 있으면 --commit-meta는 실패" 1 "$?"
out="$(scan "$public" HEAD)"; check "--commit-meta 없이는 메시지를 보지 않음" 0 "$?"
git -C "$public" reset -q --hard "$pub"

hook() {
	local dir="$1" line="$2"
	(cd "$dir" && printf '%s\n' "$line" | env HOME="$fake_home" USER=zq-tester bash tools/pixy/git-hooks/pre-push origin dummy 2>&1)
}
out="$(hook "$public" "refs/heads/public $pub refs/heads/main $zero")"; check "pre-push: 공개 신원 public → main 통과" 0 "$?"
out="$(hook "$public" "refs/heads/main $pub refs/heads/main $zero")"; check "pre-push: main → main 거부" 1 "$?"
out="$(hook "$public" "refs/heads/public $pub refs/heads/other $zero")"; check "pre-push: public → other 거부" 1 "$?"
out="$(hook "$public" "(delete) $zero refs/heads/main $pub")"; check "pre-push: 삭제 거부" 1 "$?"
out="$(hook "$public" "refs/heads/public 1111111111111111111111111111111111111111 refs/heads/main $zero")"; check "pre-push: 목록을 만들 수 없으면 거부" 1 "$?"
contains "목록 실패 메시지" "커밋 목록을 만들지 못해" "$out"
out="$(hook "$public" "refs/heads/public $pub refs/heads/main 2222222222222222222222222222222222222222")"; check "pre-push: 원격 기준 커밋이 로컬에 없으면 전체 이력을 검사해 통과" 0 "$?"
out="$(hook "$repo" "refs/heads/public $(git -C "$repo" rev-parse HEAD) refs/heads/main $zero")"; check "pre-push: 비공개 작성자 거부" 1 "$?"
contains "작성자 거부 메시지" "공개용 신원" "$out"
git -C "$public" -c user.name="$fake_name" commit -q --allow-empty -m "name only"
out="$(hook "$public" "refs/heads/public $(git -C "$public" rev-parse HEAD) refs/heads/main $zero")"; check "pre-push: 이름만 비공개여도 거부" 1 "$?"
git -C "$public" reset -q --hard "$pub"
mkdir -p "$public/docs" && echo x > "$public/docs/a.md" && git -C "$public" add -A && git -C "$public" commit -q -m "private path"
out="$(hook "$public" "refs/heads/public $(git -C "$public" rev-parse HEAD) refs/heads/main $zero")"; check "pre-push: 비공개 경로 거부" 1 "$?"
git -C "$public" reset -q --hard "$pub"
mv "$public/tools/pixy/public-identity.txt" "$public/tools/pixy/public-identity.txt.off"
out="$(hook "$public" "refs/heads/public $pub refs/heads/main $zero")"; check "pre-push: 신원 목록이 없으면 거부" 1 "$?"
mv "$public/tools/pixy/public-identity.txt.off" "$public/tools/pixy/public-identity.txt"

bare="$tmp/remote.git"
git init -q --bare -b main "$bare"
flow="$tmp/flow"
new_repo "$flow"
git -C "$flow" remote add origin "$bare"
git -C "$flow" config core.hooksPath "$flow/tools/pixy/git-hooks"
git -C "$flow" config remote.origin.push refs/heads/public:refs/heads/main
out="$(cd "$flow" && env HOME="$fake_home" USER=zq-tester bash tools/pixy/publish.sh push 2>&1)"; check "publish.sh push 정상 호출은 통과" 0 "$?"
check "원격 main이 public과 같음" "$(git -C "$flow" rev-parse public)" "$(git -C "$bare" rev-parse main 2>/dev/null)"
out="$(cd "$flow" && git push origin main:main 2>&1)"; check "main:main 직접 push는 훅이 거부" 1 "$?"
out="$(cd "$flow" && git push origin main:refs/heads/leak 2>&1)"; check "임의 refspec push는 훅이 거부" 1 "$?"
check "원격에 새 브랜치가 생기지 않음" "main" "$(git -C "$bare" for-each-ref --format='%(refname:short)' refs/heads)"

lockrepo="$tmp/lock"
new_repo "$lockrepo"
mkdir "$lockrepo/.git/pixy-publish.lock" && echo 999999 > "$lockrepo/.git/pixy-publish.lock/pid"
out="$(cd "$lockrepo" && env HOME="$fake_home" USER=zq-tester bash tools/pixy/publish.sh 2>&1)"; check "publish.sh: 죽은 프로세스의 잠금은 치우고 진행" 0 "$?"
new_repo "$tmp/par"
(cd "$tmp/par" && env HOME="$fake_home" USER=zq-tester bash tools/pixy/publish.sh >"$tmp/par1.log" 2>&1; echo $? > "$tmp/par1.rc") &
(cd "$tmp/par" && env HOME="$fake_home" USER=zq-tester bash tools/pixy/publish.sh >"$tmp/par2.log" 2>&1; echo $? > "$tmp/par2.rc") &
wait
check "publish.sh: 동시 실행 둘 다 성공" "0 0" "$(cat "$tmp/par1.rc") $(cat "$tmp/par2.rc")"
check "publish.sh: 동시 실행해도 스냅샷은 하나" 1 "$(git -C "$tmp/par" rev-list --count public)"
check "publish.sh: 잠금이 남지 않음" "" "$(ls -d "$tmp/par/.git/pixy-publish.lock" 2>/dev/null)"

exit "$status"
